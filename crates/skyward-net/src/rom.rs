//! Xiaomi ROM history from XiaomiROM.com's public device catalogue.
//! Download payloads are accepted only when hosted by Xiaomi's official domains.

use anyhow::{bail, ensure, Context, Result};

const SERIES: &str = "https://xiaomirom.com/series/";
const SITE: &str = "https://xiaomirom.com";

/// A historical ROM entry whose payload is hosted by Xiaomi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rom {
    pub name: String,
    pub version: String,
    pub url: String,
    pub method: Method,
    pub branch: String,
    pub region: Option<String>,
    pub android: Option<String>,
    pub size: Option<String>,
    pub md5: Option<String>,
    pub released: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method { Recovery, Fastboot }

/// Return device codenames listed in XiaomiROM.com's public device index.
pub fn devices(agent: &ureq::Agent) -> Result<Vec<String>> {
    let html = fetch_text(agent, SERIES)?;
    let mut names = Vec::new();
    for (href, label, _) in anchors(&html) {
        if !href.contains("/rom/") { continue; }
        if let Some((_, tail)) = label.rsplit_once('(')
            && let Some((codename, _)) = tail.split_once(')')
        {
            let codename = codename.trim();
            if valid_codename(codename) {
                names.push(codename.to_owned());
            }
        }
    }
    names.sort();
    names.dedup();
    ensure!(!names.is_empty(), "XiaomiROM device index contained no device entries");
    Ok(names)
}

/// Fetch historical ROM entries by locating the device topic and resolving
/// each version's detail page to its official Xiaomi download URL.
pub fn history(agent: &ureq::Agent, codename: &str) -> Result<Vec<Rom>> {
    ensure!(valid_codename(codename), "invalid device codename {codename:?}");
    let index = fetch_text(agent, SERIES).context("open XiaomiROM device index")?;
    let topic = anchors(&index).into_iter().find_map(|(href, label, _)| {
        (href.contains("/rom/") && label.to_ascii_lowercase().contains(&format!("({})", codename.to_ascii_lowercase())))
            .then(|| absolute_url(&href))
    }).with_context(|| format!("XiaomiROM has no device page for {codename}"))?;
    let page = fetch_text(agent, &topic).with_context(|| format!("open XiaomiROM device page {topic}"))?;
    let mut found = Vec::new();
    for (href, label, offset) in anchors(&page) {
        if !label.trim().eq_ignore_ascii_case("download") || !href.contains("/download/") { continue; }
        let prefix = &page[..offset.min(page.len())];
        let lower = prefix.to_ascii_lowercase();
        let method = if lower.rfind("recovery").unwrap_or(0) > lower.rfind("fastboot").unwrap_or(0) {
            Method::Recovery
        } else { Method::Fastboot };
        let branch = if lower.rfind("weekly/beta").unwrap_or(0) > lower.rfind("stable").unwrap_or(0) { "beta" } else { "stable" };
        let detail_url = absolute_url(&href);
        let detail = fetch_text(agent, &detail_url).with_context(|| format!("open ROM details {detail_url}"))?;
        let (name, url) = official_download(&detail, method).with_context(|| format!("find Xiaomi {method:?} download link on {detail_url}"))?;
        if !name.to_ascii_lowercase().contains(&codename.to_ascii_lowercase()) { continue; }
        let version = version_from_name(&name);
        let region = page_region(&page);
        let entry = Rom {
            name, version, url, method, branch: branch.to_string(), region,
            android: None, size: None, md5: None, released: None,
        };
        if !found.iter().any(|r: &Rom| r.url == entry.url) { found.push(entry); }
    }
    if found.is_empty() { bail!("XiaomiROM returned no official ROM download links for {codename}"); }
    Ok(found)
}

fn fetch_text(agent: &ureq::Agent, url: &str) -> Result<String> {
    ensure!(url.starts_with("https://xiaomirom.com/"), "refusing non-XiaomiROM index URL");
    let mut response = agent.get(url)
        .header("User-Agent", "Skyward-Recovery/1.0")
        .header("Accept", "text/html,application/xhtml+xml")
        .call().with_context(|| format!("connect to {url}"))?;
    ensure!(response.status().is_success(), "XiaomiROM answered {} for {url}", response.status());
    response.body_mut().read_to_string().context("read XiaomiROM page")
}

/// Extract simple HTML anchors without adding a large HTML parser dependency.
fn anchors(html: &str) -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = html[cursor..].to_ascii_lowercase().find("<a ") {
        let begin = cursor + rel;
        let Some(tag_end_rel) = html[begin..].find('>') else { break };
        let tag_end = begin + tag_end_rel;
        let tag = &html[begin..=tag_end];
        let lower = tag.to_ascii_lowercase();
        let Some(href_at) = lower.find("href=") else { cursor = tag_end + 1; continue };
        let value_start = href_at + 5;
        let quote = tag.as_bytes().get(value_start).copied().unwrap_or(b' ');
        if quote != b'"' && quote != b'\'' { cursor = tag_end + 1; continue; }
        let value_begin = value_start + 1;
        let Some(value_end_rel) = tag[value_begin..].find(quote as char) else { cursor = tag_end + 1; continue };
        let href = decode_entities(&tag[value_begin..value_begin + value_end_rel]);
        let Some(close_rel) = html[tag_end + 1..].to_ascii_lowercase().find("</a>") else { cursor = tag_end + 1; continue };
        let close = tag_end + 1 + close_rel;
        let label = strip_tags(&html[tag_end + 1..close]);
        out.push((href, label, begin));
        cursor = close + 4;
    }
    out
}

fn strip_tags(value: &str) -> String {
    let mut out = String::new(); let mut inside = false;
    for ch in value.chars() { match ch { '<' => inside = true, '>' => inside = false, _ if !inside => out.push(ch), _ => {} } }
    decode_entities(&out).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_entities(value: &str) -> String {
    value.replace("&amp;", "&").replace("&#038;", "&").replace("&quot;", "\"").replace("&#039;", "'").replace("&nbsp;", " ")
}

fn absolute_url(href: &str) -> String {
    if href.starts_with("https://") { href.to_owned() }
    else if href.starts_with('/') { format!("{SITE}{href}") }
    else { format!("{SITE}/{href}") }
}

/// XiaomiROM currently labels these anchors in Chinese ("小米官方") on
/// some pages and in English ("Xiaomi Server") on others. Do not depend on
/// translated anchor text: validate the host and package extension instead.
fn official_download(html: &str, method: Method) -> Result<(String, String)> {
    let extension = match method { Method::Recovery => ".zip", Method::Fastboot => ".tgz" };
    for (href, _label, _) in anchors(html) {
        if !is_xiaomi_download_url(&href) { continue; }
        let name = href.split(['?', '#']).next().unwrap_or(&href)
            .rsplit('/').next().unwrap_or("").to_string();
        if name.to_ascii_lowercase().ends_with(extension) {
            return Ok((name, href));
        }
    }
    bail!("no official Xiaomi {extension} download link found")
}

fn version_from_name(name: &str) -> String {
    let stem = name
        .rsplit_once('.')
        .map(|(stem, extension)| {
            if extension.eq_ignore_ascii_case("zip") || extension.eq_ignore_ascii_case("tgz") {
                stem
            } else {
                name
            }
        })
        .unwrap_or(name);

    let upper = stem.to_ascii_uppercase();
    if let Some(at) = upper.find("OS") {
        let tail = &stem[at..];
        let mut end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
            .unwrap_or(tail.len());

        // Fastboot filenames append a build date after the ROM version,
        // for example: OS3.0.1.0.WNBCNXM_20261010.0000.00_16.0_cn.
        // The date is package metadata, not part of the MIUI version.
        let bytes = tail.as_bytes();
        for index in 1..bytes.len().saturating_sub(7) {
            if bytes[index] == b'_' &&
                bytes[index + 1..index + 9].len() == 8 &&
                bytes[index + 1..index + 9].iter().all(u8::is_ascii_digit)
            {
                end = end.min(index);
                break;
            }
        }
        return tail[..end].to_string();
    }
    stem.to_string()
}

fn page_region(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    if lower.contains("china fastboot &amp; recovery") { Some("China".into()) }
    else if lower.contains("global fastboot &amp; recovery") { Some("Global".into()) }
    else if lower.contains("europe fastboot &amp; recovery") { Some("Europe".into()) }
    else { None }
}

fn valid_codename(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Accept HTTPS links on miui.com itself or a subdomain, with no userinfo,
/// non-standard port, or fragment.
pub fn is_xiaomi_download_url(url: &str) -> bool {
    let Some(authority) = url.strip_prefix("https://").and_then(|s| s.split('/').next()) else { return false };
    if authority.contains('@') || authority.contains('#') { return false; }
    let host = authority.split(':').next().unwrap_or(authority).to_ascii_lowercase();
    if authority.contains(':') && !authority.ends_with(":443") { return false; }
    host == "miui.com" || host.ends_with(".miui.com")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_safe_codenames_and_xiaomi_hosts() {
        assert!(valid_codename("shennong"));
        assert!(!valid_codename("../shennong"));
        assert!(!valid_codename(""));
        assert!(is_xiaomi_download_url("https://bigota.d.miui.com/a.zip"));
        assert!(is_xiaomi_download_url("https://miui.com/a.zip"));
        assert!(!is_xiaomi_download_url("https://example.com/a.zip"));
        assert!(!is_xiaomi_download_url("https://miui.com.evil.example/a.zip"));
        assert!(!is_xiaomi_download_url("https://evil@bigota.d.miui.com/a.zip"));
        assert!(!is_xiaomi_download_url("https://bigota.d.miui.com:8443/a.zip"));
        assert!(!is_xiaomi_download_url("http://bigota.d.miui.com/a.zip"));
    }

    #[test]
    fn extracts_chinese_and_english_official_download_anchors() {
        let html = r#"
            <a href="https://bigota.d.miui.com/a/shennong-ota_full-OS3.0.1.0.WNBCNXM-user-16.0.zip">小米官方</a>
            <a href="https://bigota.d.miui.com/b/shennong_images_OS3.0.1.0.WNBCNXM_20261010.tgz">小米官方 #2</a>
            <a href="https://bigota.d.miui.com/c/miui_SHENNONG_OS3.0.2.0.WNBCNXM.zip">Xiaomi Server</a>
            <a href="https://example.com/shennong-ota.zip">小米官方</a>
        "#;
        let recovery = official_download(html, Method::Recovery).unwrap();
        let fastboot = official_download(html, Method::Fastboot).unwrap();
        assert!(recovery.0.ends_with(".zip"));
        assert!(recovery.0.contains("OS3.0.1.0"));
        assert!(fastboot.0.ends_with(".tgz"));
        assert!(fastboot.0.contains("OS3.0.1.0"));
        assert_eq!(version_from_name(&recovery.0), "OS3.0.1.0.WNBCNXM");
        assert_eq!(version_from_name(&fastboot.0), "OS3.0.1.0.WNBCNXM");
        assert_eq!(
            version_from_name("shennong_images_OS3.0.310.0.WNBCNXM_20261010.0000.00_16.0_cn_5d49e82771.tgz"),
            "OS3.0.310.0.WNBCNXM"
        );
    }
}
