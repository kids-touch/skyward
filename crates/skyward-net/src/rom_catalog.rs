//! Recovery-ROM catalogue adapters for MIUIER and MIUIVER.
//!
//! This module deliberately treats the two sites as independent sources:
//! one failing does not invalidate results from the other. Only complete
//! Recovery ZIPs are admitted; Fastboot archives and incremental OTA files
//! are rejected before they can reach a caller.

use aes::Aes128;
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use cbc::{Decryptor, Encryptor};
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use serde_json::{Value, json};
use std::io::Read;
use ureq::ResponseExt;

/// Preferred Cloudflare Pages API; GitHub Raw may reset connections on some networks.
pub const MIUIER_API_DEVICE_URL: &str = "https://api.miuier.com/api/v3/devices/";
/// GitHub-backed CDN fallback.
pub const MIUIER_CDN_DEVICE_URL: &str = "https://cdn.jsdelivr.net/gh/HegeKen/miroms@master/api/v3/devices/";
/// Direct GitHub Raw is retained as the final fallback.
pub const MIUIER_RAW_DEVICE_URL: &str = "https://raw.githubusercontent.com/HegeKen/miroms/master/api/v3/devices/";
pub const MIUIVER_SEARCH_URL: &str = "https://miuiver.com/wp-json/wp/v2/posts?search=";
pub const MIUIVER_REST_ROUTE_URL: &str = "https://miuiver.com/?rest_route=/wp/v2/posts&search=";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RomSource {
    Miuier,
    Miuiver,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryRom {
    pub codename: String,
    pub model: String,
    pub version: String,
    pub android: Option<String>,
    pub region: Option<String>,
    /// MIUIER branch ID required by Xiaomi's signed OTA-link endpoint.
    pub branch_code: Option<String>,
    /// MIUIER branch tag (`F` or `X`) required by the signed-link endpoint.
    pub branch_tag: Option<String>,
    /// MIUIER zone value used by the signed-link endpoint.
    pub zone: Option<u32>,
    pub release_date: Option<String>,
    pub filename: String,
    /// Direct HTTPS URL. MIUIER's filename/build pair is resolved using
    /// Xiaomi's public CDN path convention; MIUIVER supplies its own link.
    pub url: Option<String>,
    pub source: RomSource,
}

/// Parse the documented MIUIER V3 device document. `recovery` is the only
/// package field consumed; `fastboot` is intentionally ignored.
pub fn parse_miuier(codename: &str, document: &str) -> Result<Vec<RecoveryRom>> {
    let root: Value = serde_json::from_str(document).context("MIUIER device JSON is invalid")?;
    let mut found = Vec::new();
    let branches = root.get("branches").and_then(Value::as_array).context("MIUIER response has no branches array")?;
    let model = root.get("name").and_then(|n| n.get("zh")).and_then(Value::as_str)
        .or_else(|| root.get("name").and_then(|n| n.get("en")).and_then(Value::as_str))
        .unwrap_or(codename).to_owned();
    for branch in branches {
        let region = branch.get("region").and_then(Value::as_str).map(str::to_owned);
        let branch_code = branch.get("id").and_then(Value::as_str).map(str::to_owned);
        let branch_tag = branch.get("tags")
            .and_then(|v| v.get("branchtag").or_else(|| v.get("btag")))
            .and_then(Value::as_str).map(str::to_owned);
        let zone = branch.get("zone").and_then(|v| {
            v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        }).and_then(|v| u32::try_from(v).ok());
        let Some(roms) = branch.get("roms").and_then(Value::as_array) else { continue };
        for rom in roms {
            let Some(filename) = rom.get("recovery").and_then(Value::as_str).filter(|s| is_recovery_zip(s)) else { continue };
            let version = rom.get("miui").and_then(Value::as_str)
                .or_else(|| rom.get("version").and_then(Value::as_str)).unwrap_or("");
            if version.is_empty() { continue; }
            let url = ["recovery_url", "download_url", "url"].iter()
                .find_map(|key| rom.get(*key).and_then(Value::as_str))
                .filter(|url| url.starts_with("https://"))
                .map(str::to_owned)
                // MIUIER publishes the exact official Recovery filename and
                // ROM build. Xiaomi's public CDN convention is
                // https://bigota.d.miui.com/<build>/<filename>.
                .or_else(|| Some(format!("https://bigota.d.miui.com/{version}/{filename}")));
            found.push(RecoveryRom {
                codename: codename.to_owned(), model: model.clone(),
                version: version.to_owned(),
                android: rom.get("android").and_then(Value::as_str).map(str::to_owned),
                region: region.clone(),
                branch_code: branch_code.clone(),
                branch_tag: branch_tag.clone(),
                zone,
                release_date: rom.get("release").and_then(Value::as_str).map(str::to_owned),
                filename: filename.to_owned(), url, source: RomSource::Miuier,
            });
        }
    }
    Ok(found)
}

/// Parse a WordPress REST response from MIUIVER's phone-firmware posts.
/// Posts are accepted only when the codename occurs as a whole token and a
/// direct ZIP anchor is explicitly labelled as Recovery/card-flash. This
/// avoids mistaking a line-flash or incremental OTA link for a Recovery ROM.
pub fn parse_miuiver(codename: &str, document: &str) -> Result<Vec<RecoveryRom>> {
    let root: Value = serde_json::from_str(document).context("MIUIVER WordPress response is invalid")?;
    let posts = root.as_array().context("MIUIVER response is not a post array")?;
    let mut found = Vec::new();
    for post in posts {
        let title = post.get("title").and_then(|v| v.get("rendered")).and_then(Value::as_str).unwrap_or("");
        let content = post.get("content").and_then(|v| v.get("rendered")).and_then(Value::as_str).unwrap_or("");
        let slug = post.get("slug").and_then(Value::as_str).unwrap_or("");
        let joined = format!("{title} {slug} {content}");
        if !contains_token(&joined, codename) { continue; }
        let model = strip_tags(title).trim().to_owned();
        let page_url = post.get("link").and_then(Value::as_str).unwrap_or("");
        for (href, label, context) in html_anchors(content) {
            let marker = format!("{} {}", label, context).to_ascii_lowercase();
            if !href.to_ascii_lowercase().ends_with(".zip") || !is_recovery_zip(&href) { continue; }
            let recovery_label = marker.contains("recovery") || marker.contains("卡刷") || marker.contains("完整包") || marker.contains("完整刷机包");
            let excluded = marker.contains("fastboot") || marker.contains("线刷") || marker.contains("增量") || marker.contains("ota增量") || marker.contains("incremental");
            if !recovery_label || excluded { continue; }
            let version = find_version(&format!("{label} {context} {model}"));
            let Some(version) = version else { continue };
            found.push(RecoveryRom {
                codename: codename.to_owned(), model: if model.is_empty() { codename.to_owned() } else { model.clone() },
                version, android: None, region: None,
                branch_code: None, branch_tag: None, zone: None,
                release_date: None,
                filename: href.split(['?', '#']).next().unwrap_or(&href).rsplit('/').next().unwrap_or("recovery.zip").to_owned(),
                url: href.starts_with("https://").then_some(href), source: RomSource::Miuiver,
            });
        }
        // A post page is retained as a source hint only; it is never treated
        // as a package URL.
        let _ = page_url;
    }
    Ok(found)
}

/// Merge independent source results. The first source wins a duplicate,
/// while a second source may fill a missing direct URL.
pub fn merge_sources(sources: impl IntoIterator<Item = Vec<RecoveryRom>>) -> Vec<RecoveryRom> {
    let mut merged: Vec<RecoveryRom> = Vec::new();
    for rows in sources {
        for row in rows {
            if !is_recovery_zip(&row.filename) { continue; }
            // MIUIVER posts do not always expose a region. Treat an unknown
            // region as compatible with a known one so the same build is not
            // shown twice merely because one source omits that field.
            let duplicate = merged.iter_mut().find(|existing| {
                existing.codename.eq_ignore_ascii_case(&row.codename)
                    && existing.version.eq_ignore_ascii_case(&row.version)
                    && (existing.region.is_none() || row.region.is_none() || existing.region == row.region)
            });
            if let Some(existing) = duplicate {
                // Xiaomi's signed OTA endpoint only signs the branch's current
                // release. When MIUIVER has the same build with an explicit
                // Recovery ZIP URL, prefer that direct link over MIUIER's
                // branch-signing flow (which rejects historical builds).
                if row.source == RomSource::Miuiver && row.url.is_some() {
                    existing.url = row.url.clone();
                    existing.source = RomSource::Miuiver;
                } else if existing.url.is_none() {
                    existing.url = row.url.clone();
                }
                if existing.region.is_none() { existing.region = row.region; }
                if existing.branch_code.is_none() { existing.branch_code = row.branch_code; }
                if existing.branch_tag.is_none() { existing.branch_tag = row.branch_tag; }
                if existing.zone.is_none() { existing.zone = row.zone; }
                if existing.release_date.is_none() { existing.release_date = row.release_date; }
                if existing.android.is_none() { existing.android = row.android; }
            } else {
                merged.push(row);
            }
        }
    }
    merged.sort_by(|a, b| b.release_date.cmp(&a.release_date).then_with(|| b.version.cmp(&a.version)));
    merged
}

/// Fetch the MIUIER V3 device document. Try the project's API host first,
/// then a CDN mirror, and finally GitHub Raw. A failure of one host does not
/// prevent trying the remaining hosts.
pub fn fetch_miuier(agent: &ureq::Agent, codename: &str) -> Result<Vec<RecoveryRom>> {
    validate_codename(codename)?;

    let urls = [
        format!("{MIUIER_API_DEVICE_URL}{codename}.json"),
        format!("{MIUIER_CDN_DEVICE_URL}{codename}.json"),
        format!("{MIUIER_RAW_DEVICE_URL}{codename}.json"),
    ];
    let mut errors = Vec::new();

    for url in urls {
        let result = (|| -> Result<String> {
            let mut response = agent.get(&url).call()
                .with_context(|| format!("request {url}"))?;
            response.body_mut().read_to_string()
                .with_context(|| format!("read response from {url}"))
        })();

        match result {
            Ok(body) => match parse_miuier(codename, &body) {
                Ok(rows) => return Ok(rows),
                Err(error) => errors.push(format!("{url}: invalid response: {error:#}")),
            },
            Err(error) => errors.push(format!("{url}: {error:#}")),
        }
    }

    bail!("all MIUIER endpoints failed: {}", errors.join(" | "))
}

/// Fetch matching MIUIVER posts. Some hosts/WAFs reject the pretty `/wp-json/`
/// route for external clients, so retry the equivalent WordPress `rest_route`
/// form before reporting a source error.
pub fn fetch_miuiver(agent: &ureq::Agent, codename: &str) -> Result<Vec<RecoveryRom>> {
    validate_codename(codename)?;
    let url = format!("{}{codename}&per_page=100", MIUIVER_SEARCH_URL);
    let fallback_url = format!("{}{codename}&per_page=100", MIUIVER_REST_ROUTE_URL);
    let body = match agent.get(&url).call() {
        Ok(mut response) => response.body_mut().read_to_string().context("read MIUIVER response")?,
        Err(primary_error) => {
            let mut response = agent.get(&fallback_url).call()
                .with_context(|| format!("request MIUIVER REST route {fallback_url} after {url} failed: {primary_error}"))?;
            response.body_mut().read_to_string().context("read MIUIVER fallback response")?
        }
    };
    parse_miuiver(codename, &body)
}

/// Resolve a MIUIER ROM to a fresh, Xiaomi-signed download URL.
///
/// MIUIER's catalogue contains the exact ZIP filename but not a permanent
/// signed URL. Xiaomi's `miotaV3.php` endpoint signs only the branch's current
/// release; attempting to download a guessed `bigota` URL can return HTTP 403.
pub fn resolve_miuier_download(agent: &ureq::Agent, rom: &RecoveryRom) -> Result<String> {
    if rom.source != RomSource::Miuier {
        return rom.url.clone().context("该 ROM 没有可用的下载地址");
    }

    let branch_code = rom.branch_code.as_deref().context("MIUIER ROM 缺少分支代号，无法申请签名下载链接")?;
    let branch_tag = rom.branch_tag.as_deref().context("MIUIER ROM 缺少分支标记，无法申请签名下载链接")?;
    let region = rom.region.as_deref().context("MIUIER ROM 缺少区域信息，无法申请签名下载链接")?;
    let android = rom.android.as_deref().context("MIUIER ROM 缺少 Android 版本，无法申请签名下载链接")?;
    let zone = rom.zone.context("MIUIER ROM 缺少 zone 信息，无法申请签名下载链接")?;

    let sdk = match android {
        "17.0" => "37",
        "16.0" | "16" => "36",
        "15.0" | "15" => "35",
        "14.0" | "14" => "34",
        "13.0" | "13" => "33",
        "12.0" | "12" => "31",
        "11.0" | "11" => "30",
        "10.0" | "10" => "29",
        _ => bail!("不支持的 Android 版本：{android}"),
    };
    let region_field = match region.to_ascii_lowercase().as_str() {
        "cn" => "CN",
        "global" => "GL",
        _ => region,
    };
    let pn = branch_code.strip_suffix("_global").unwrap_or(branch_code);

    // Keep the fixed fields: Xiaomi's OTA endpoint expects the full form.
    let form = json!({
        "obv": "OS1.0",
        "channel": "",
        "sys": "0",
        "bv": "816",
        "id": "",
        "sn": "0x0000043b716a25f1",
        "a": "0",
        "b": branch_tag,
        "c": android,
        "unlock": "0",
        "d": branch_code,
        "lockZoneChannel": "normal",
        "f": "1",
        "ov": rom.version,
        "g": "9b65722a06722e8d8dffa35a9fd58586",
        "i": "14db85f96df2efc324323fa7679f0d847ff53f3bff7179ea0c778ce5d980bc03",
        "i2": "2cd7c24f21e33b236fc63f26d044227b96d8b39a80400654f88182322688793b",
        "isR": "0",
        "l": "zh_CN",
        "n": "",
        "p": rom.codename,
        "pb": "Redmi",
        "r": region_field,
        "v": rom.version,
        "sdk": sdk,
        "pn": pn,
        "options": {
            "zone": zone,
            "hashId": "dae7d50f696d7403",
            "ab": "1",
            "previewPlan": "0",
            "sv": 3,
            "av": "8.8.8",
            "cv": rom.version
        }
    });
    let plain = serde_json::to_string(&form).context("序列化小米 OTA 请求")?;
    let encrypted = miui_encrypt(&plain)?;

    let mut response = agent.post("https://update.miui.com/updates/miotaV3.php")
        .header("User-Agent", "Dalvik/2.1.0 (Linux; U; Android 13; MI 9 Build/TKQ1.220829.002)")
        .header("Cookie", "serviceToken=;")
        .header("Accept", "*/*")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(format!("q={encrypted}&s=1&t="))
        .context("请求小米 OTA 签名接口失败")?;

    let body = response.body_mut().read_to_string().context("读取小米 OTA 签名响应")?;
    let cipher = body.trim().split("q=").next().unwrap_or("").trim();
    if cipher.is_empty() || cipher.starts_with('{') {
        bail!("小米 OTA 接口没有返回签名下载信息");
    }
    let decoded = miui_decrypt(cipher).context("解密小米 OTA 签名响应失败")?;
    let parsed: Value = serde_json::from_str(&decoded).context("小米 OTA 响应 JSON 无效")?;
    let latest = parsed.get("LatestRom").context("小米 OTA 没有返回 LatestRom")?;
    let latest_version = latest.get("version").and_then(Value::as_str).unwrap_or("");
    let filename = latest.get("filename").and_then(Value::as_str).unwrap_or("");

    if latest_version != rom.version {
        bail!("该 ROM 不是此分支当前可签名的版本（请求：{}；当前可签名版本：{}）。请在列表中选择当前版本，或使用 MIUIVER 提供的下载链接。", rom.version, if latest_version.is_empty() { "未知" } else { latest_version });
    }
    if !filename.contains("?t=") || !filename.contains("&s=") {
        bail!("小米 OTA 返回的下载文件名没有有效签名，拒绝使用可能返回 HTTP 403 的直链");
    }

    let mirrors = parsed.get("MirrorList").and_then(Value::as_array)
        .context("小米 OTA 响应没有 MirrorList")?;
    for mirror in mirrors {
        let Some(mirror) = mirror.as_str() else { continue };
        if mirror.starts_with("https://") && (mirror.contains("superota") || mirror.contains("ultimateota")) {
            return Ok(format!("{}/{}/{}", mirror.trim_end_matches('/'), latest_version, filename));
        }
    }
    bail!("小米 OTA 没有返回可用的 superota / ultimateota 下载镜像")
}

const MIUI_OTA_KEY: &[u8; 16] = b"miuiotavalided11";
const MIUI_OTA_IV: &[u8; 16] = b"0102030405060708";

fn miui_encrypt(plain: &str) -> Result<String> {
    let encrypted = Encryptor::<Aes128>::new(MIUI_OTA_KEY.into(), MIUI_OTA_IV.into())
        .encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes());
    let base64 = BASE64.encode(encrypted);
    Ok(percent_encode(&base64))
}

fn miui_decrypt(encoded: &str) -> Result<String> {
    let bytes = BASE64.decode(encoded).context("小米 OTA 响应不是有效 Base64")?;
    let decrypted = Decryptor::<Aes128>::new(MIUI_OTA_KEY.into(), MIUI_OTA_IV.into())
        .decrypt_padded_vec_mut::<Pkcs7>(&bytes)
        .map_err(|_| anyhow::anyhow!("小米 OTA 响应 AES 解密失败"))?;
    let text = String::from_utf8(decrypted).context("小米 OTA 响应不是 UTF-8")?;
    let end = text.rfind('}').context("小米 OTA 响应不是 JSON")?;
    Ok(text[..=end].to_owned())
}

fn percent_encode(value: &str) -> String {
    const UNRESERVED: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_.-~";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let ch = byte as char;
        if UNRESERVED.contains(ch) {
            out.push(ch);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}


/// Probe a Recovery ZIP URL using a real ranged GET (not a URL-presence
/// check). ureq follows ordinary HTTP redirects; the final URL, status,
/// content type and first response byte are checked before the row is kept.
pub fn probe_recovery_download(agent: &ureq::Agent, rom: &RecoveryRom) -> Result<()> {
    let url = match &rom.source {
        RomSource::Miuier => resolve_miuier_download(agent, rom)?,
        RomSource::Miuiver => rom.url.clone().context("没有 HTTPS 下载地址")?,
    };
    if !url.starts_with("https://") {
        bail!("下载地址不是 HTTPS");
    }
    let mut response = agent.get(&url)
        .header("Range", "bytes=0-0")
        .header("User-Agent", "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 Chrome/120 Mobile Safari/537.36")
        .header("Accept", "*/*")
        .call()
        .with_context(|| format!("探测下载链接：{url}"))?;
    let status = response.status().as_u16();
    if status != 200 && status != 206 {
        bail!("HTTP {status}");
    }
    // ureq 3.x exposes the final response URI via get_uri().
    // Check the parsed scheme instead of comparing a URL string prefix.
    let final_uri = response.get_uri();
    if final_uri.scheme_str() != Some("https") {
        bail!("重定向到了非 HTTPS 地址");
    }
    if let Some(kind) = response.headers().get("content-type").and_then(|v| v.to_str().ok()) {
        let kind = kind.to_ascii_lowercase();
        if kind.contains("text/html") || kind.contains("application/json") {
            bail!("服务器返回网页或错误信息，不是 ROM 文件");
        }
    }
    let mut first = [0u8; 1];
    let got = response.body_mut().with_config().limit(1).reader()
        .read(&mut first).context("读取下载探测响应")?;
    if got == 0 {
        bail!("下载响应为空");
    }
    Ok(())
}

pub fn fetch_catalog(agent: &ureq::Agent, codename: &str) -> (Vec<RecoveryRom>, Vec<String>) {
    let mut all = Vec::new();
    let mut errors = Vec::new();
    match fetch_miuier(agent, codename) { Ok(rows) => all.push(rows), Err(e) => errors.push(format!("MIUIER: {e:#}")) }
    match fetch_miuiver(agent, codename) { Ok(rows) => all.push(rows), Err(e) => errors.push(format!("MIUIVER: {e:#}")) }
    (merge_sources(all), errors)
}

pub fn is_recovery_zip(filename: &str) -> bool {
    let path = filename.split(['?', '#']).next().unwrap_or(filename);
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".zip")
        && !lower.ends_with(".ota.zip")
        && !lower.contains("incremental")
        && !lower.contains("fastboot")
        && !lower.ends_with(".tgz")
        && !lower.ends_with(".tar.gz")
}

fn validate_codename(codename: &str) -> Result<()> {
    if codename.is_empty() || !codename.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        bail!("invalid device codename");
    }
    Ok(())
}

fn contains_token(haystack: &str, needle: &str) -> bool {
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    h.match_indices(&n).any(|(at, _)| {
        let before = h[..at].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric());
        let after = h[at + n.len()..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric());
        before && after
    })
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in s.chars() {
        match c { '<' => inside = true, '>' => inside = false, _ if !inside => out.push(c), _ => {} }
    }
    out.replace("&amp;", "&").replace("&#8211;", "–").replace("&#8212;", "—").replace("&nbsp;", " ")
}

fn html_anchors(html: &str) -> Vec<(String, String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find("<a ") {
        let start = cursor + rel;
        let Some(end_tag_rel) = lower[start..].find('>') else { break };
        let end_tag = start + end_tag_rel;
        let Some(close_rel) = lower[end_tag..].find("</a>") else { break };
        let close = end_tag + close_rel;
        let tag = &html[start..=end_tag];
        let tag_lower = tag.to_ascii_lowercase();
        let href = tag_lower.find("href=").and_then(|at| {
            let tail = &tag[at + 5..];
            let quote = tail.chars().next()?;
            if quote == '\'' || quote == '"' { Some(tail[1..].split(quote).next()?.to_owned()) }
            else { Some(tail.split_whitespace().next()?.trim_end_matches('>').to_owned()) }
        });
        if let Some(href) = href {
            let label = strip_tags(&html[end_tag + 1..close]);
            // Keep context local to this anchor. Looking both before and
            // after the link can accidentally include the next download
            // section (for example, a Fastboot section immediately following
            // a Recovery link) and reject an otherwise valid Recovery ZIP.
            let mut from = start.saturating_sub(180);
            while from > 0 && !html.is_char_boundary(from) { from -= 1; }
            let context = strip_tags(&html[from..start]);
            out.push((href, label, context));
        }
        cursor = close + 4;
    }
    out
}

fn find_version(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    for start in 0..bytes.len() {
        if bytes[start] != b'V' && bytes[start] != b'v' && !(start + 2 <= bytes.len() && bytes[start..].starts_with(b"OS")) { continue; }
        let tail = &s[start..];
        let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' )).unwrap_or(tail.len());
        let candidate = &tail[..end];
        if candidate.matches('.').count() >= 3 && candidate.len() >= 8 { return Some(candidate.to_owned()); }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miuier_only_emits_recovery_and_ignores_fastboot() {
        let json = r#"{"name":{"zh":"小米 14 Pro"},"branches":[{"region":"cn","name":{"zh":"中国稳定版"},"roms":[{"miui":"OS2.0.1.0.VNBCNXM","android":"15.0","release":"2025-01-01","recovery":"miui_shennong_OS2.0.1.0.VNBCNXM_1234567890_15.0.zip","fastboot":"shennong_images_OS2.0.1.0.VNBCNXM.tgz"}]}]}"#;
        let rows = parse_miuier("shennong", json).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].filename.ends_with(".zip"));
        assert_eq!(rows[0].url.as_deref(), Some("https://bigota.d.miui.com/OS2.0.1.0.VNBCNXM/miui_shennong_OS2.0.1.0.VNBCNXM_1234567890_15.0.zip"));
    }

    #[test]
    fn sources_deduplicate_when_one_does_not_publish_a_region() {
        let base = RecoveryRom {
            codename: "shennong".into(), model: "Xiaomi 14 Pro".into(),
            version: "OS3.0.1.0.WMBCNXM".into(), android: None,
            region: Some("cn".into()), branch_code: Some("shennong".into()),
            branch_tag: Some("F".into()), zone: Some(1),
            release_date: Some("2026-01-01".into()),
            filename: "miui_shennong_OS3.0.1.0.WMBCNXM_0123456789_16.0.zip".into(),
            url: Some("https://bigota.d.miui.com/OS3.0.1.0.WMBCNXM/rom.zip".into()),
            source: RomSource::Miuier,
        };
        let mut second = base.clone();
        second.region = None;
        second.url = Some("https://cdn.example/recovery.zip".into());
        second.source = RomSource::Miuiver;
        let rows = merge_sources([vec![base], vec![second]]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].region.as_deref(), Some("cn"));
        assert_eq!(rows[0].url.as_deref(), Some("https://cdn.example/recovery.zip"));
        assert_eq!(rows[0].source, RomSource::Miuiver);
    }

    #[test]
    fn fastboot_and_incremental_names_are_rejected() {
        assert!(!is_recovery_zip("shennong_images_OS3.tgz"));
        assert!(!is_recovery_zip("miui_shennong_incremental.zip"));
        assert!(is_recovery_zip("miui_shennong_OS3.0.1.0.zip"));
    }

    #[test]
    fn miuiver_requires_recovery_label_and_device_match() {
        let json = r#"[{"title":{"rendered":"Xiaomi 14 Pro shennong OS3.0.1.0"},"content":{"rendered":"<p>Recovery 卡刷包</p><a href=\"https://cdn.example/recovery.zip\">OS3.0.1.0 Recovery ZIP</a><p>Fastboot 线刷包</p><a href=\"https://cdn.example/fastboot.zip\">OS3.0.1.0</a>"},"link":"https://miuiver.com/example"}]"#;
        let rows = parse_miuiver("shennong", json).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].url.as_deref(), Some("https://cdn.example/recovery.zip"));
    }
}
