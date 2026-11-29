//! Xiaomi ROM history from XiaomiROM.com's public device catalogue.
//! Download payloads are accepted only when hosted by Xiaomi's official domains.

use anyhow::{bail, ensure, Context, Result};

const SERIES: &str = "https://xiaomirom.com/series/";
const SITE: &str = "https://xiaomirom.com";
const SHENNONG_PAGE: &str =
    "https://xiaomirom.com/en/rom/xiaomi-14-pro-shennong-china-fastboot-recovery-rom/";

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

pub fn devices(agent: &ureq::Agent) -> Result<Vec<String>> {
    let html = fetch_text(agent, SERIES)?;
    let mut names = Vec::new();
    for (href, label, _) in anchors(&html) {
        if !href.contains("/rom/") { continue; }
        let text = format!("{label} {href}").to_ascii_lowercase();
        if let Some(start) = text.find('(')
            && let Some(end) = text[start + 1..].find(')')
        {
            let codename = text[start + 1..start + 1 + end].trim();
            if valid_codename(codename) { names.push(codename.to_owned()); }
        }
    }
    names.sort();
    names.dedup();
    ensure!(!names.is_empty(), "XiaomiROM device index contained no device entries");
    Ok(names)
}

pub fn history(agent: &ureq::Agent, codename: &str) -> Result<Vec<Rom>> {
    ensure!(valid_codename(codename), "invalid device codename {codename:?}");
    let index = fetch_text(agent, SERIES).context("open XiaomiROM device index")?;
    let topic = find_device_page(&index, codename)
        .with_context(|| format!("XiaomiROM has no device page for {codename}"))?;
    let page = fetch_text(agent, &topic)
        .with_context(|| format!("open XiaomiROM device page {topic}"))?;

    let mut found = Vec::new();
    for (href, _label, offset) in anchors(&page) {
        // Do not depend on the translated/changed anchor caption. The
        // /download/ URL is the stable identifier for a ROM detail page.
        if !href.to_ascii_lowercase().contains("/download/") {
            continue;
        }
        let method = method_from_heading(&page, offset).unwrap_or_else(|| {
            // Fallback for older page layouts without semantic headings.
            let prefix = &page[..offset.min(page.len())];
            let lower = prefix.to_ascii_lowercase();
            if lower.rfind("fastboot") > lower.rfind("recovery") {
                Method::Fastboot
            } else {
                Method::Recovery
            }
        });
        let branch = branch_from_heading(&page, offset);

        let detail_url = absolute_url(&href);
        let detail = fetch_text(agent, &detail_url)
            .with_context(|| format!("open ROM details {detail_url}"))?;
        let (name, url) = official_download(&detail, method)
            .with_context(|| format!("find Xiaomi {method:?} download link on {detail_url}"))?;
        if !name.to_ascii_lowercase().contains(&codename.to_ascii_lowercase()) { continue; }
        let entry = Rom {
            version: version_from_name(&name),
            name,
            url,
            method,
            branch: branch.to_string(),
            region: page_region(&page),
            android: None,
            size: None,
            md5: None,
            released: None,
        };
        if !found.iter().any(|r: &Rom| r.url == entry.url) { found.push(entry); }
    }
    if found.is_empty() { bail!("XiaomiROM returned no official ROM download links for {codename}"); }
    Ok(found)
}

/// Prefer the live device index, but keep a verified direct page fallback for
/// shennong. The index's display text and locale-prefixed URL can change.
fn find_device_page(index: &str, codename: &str) -> Option<String> {
    let wanted = codename.to_ascii_lowercase();
    let indexed = anchors(index).into_iter().find_map(|(href, label, _)| {
        if !href.contains("/rom/") { return None; }
        let haystack = format!("{label} {href}").to_ascii_lowercase();
        (haystack.contains(&wanted)).then(|| absolute_url(&href))
    });
    indexed.or_else(|| {
        if wanted == "shennong" { Some(SHENNONG_PAGE.to_string()) } else { None }
    })
}

fn fetch_text(agent: &ureq::Agent, url: &str) -> Result<String> {
    ensure!(url.starts_with("https://xiaomirom.com/"), "refusing non-XiaomiROM URL");
    let mut response = agent.get(url)
        .header("User-Agent", "Skyward-Recovery/1.0")
        .header("Accept", "text/html,application/xhtml+xml")
        .call().with_context(|| format!("connect to {url}"))?;
    ensure!(response.status().is_success(), "XiaomiROM answered {} for {url}", response.status());
    response.body_mut().read_to_string().context("read XiaomiROM page")
}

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
    let mut out = String::new();
    let mut inside = false;
    for ch in value.chars() {
        match ch {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(ch),
            _ => {}
        }
    }
    decode_entities(&out).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_entities(value: &str) -> String {
    value.replace("&amp;", "&").replace("&#038;", "&")
        .replace("&quot;", "\"").replace("&#039;", "'").replace("&nbsp;", " ")
}

fn absolute_url(href: &str) -> String {
    if href.starts_with("https://") { href.to_owned() }
    else if href.starts_with('/') { format!("{SITE}{href}") }
    else { format!("{SITE}/{href}") }
}

fn official_download(html: &str, method: Method) -> Result<(String, String)> {
    let extension = match method { Method::Recovery => ".zip", Method::Fastboot => ".tgz" };

    // XiaomiROM localizes these captions ("Xiaomi Server", "小米官方", etc.)
    // and may change their wording. Trust the validated Xiaomi host and
    // package extension, not the visible button text.
    for (href, _label, _) in anchors(html) {
        if !is_xiaomi_download_url(&href) {
            continue;
        }
        let name = href.split(['?', '#']).next().unwrap_or(&href)
            .rsplit('/').next().unwrap_or("").to_string();
        if name.to_ascii_lowercase().ends_with(extension) {
            return Ok((name, href));
        }
    }

    // Some page layouts place the direct URL in data attributes or inline
    // scripts rather than a normal anchor. Scan URL-like text as a fallback.
    for candidate in html.split_whitespace() {
        let candidate = candidate.trim_matches(|c: char| {
            matches!(c, '"' | '\\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '<' | '>')
        });
        let candidate = decode_entities(candidate);
        if is_xiaomi_download_url(&candidate) {
            let name = candidate.split(['?', '#']).next().unwrap_or(&candidate)
                .rsplit('/').next().unwrap_or("").to_string();
            if name.to_ascii_lowercase().ends_with(extension) {
                return Ok((name, candidate));
            }
        }
    }

    bail!("no official Xiaomi {extension} download link found")
}

/// Determine the flash method from the nearest preceding semantic heading.
/// This avoids the page title "Fastboot & Recovery ROM" contaminating the
/// classification of the first Fastboot section.
fn method_from_heading(html: &str, offset: usize) -> Option<Method> {
    let before = &html[..offset.min(html.len())];
    let lower = before.to_ascii_lowercase();
    let mut cursor = 0;
    let mut latest: Option<String> = None;

    while let Some(rel) = lower[cursor..].find("<h") {
        let start = cursor + rel;
        let Some(tag_end_rel) = lower[start..].find('>') else { break };
        let tag_end = start + tag_end_rel;
        let tag_name = lower[start + 1..tag_end].trim();
        if tag_name.starts_with('h') && tag_name[1..].chars().next().is_some_and(|c| c.is_ascii_digit()) {
            let level = tag_name[1..].chars().next().unwrap();
            let close_tag = format!("</h{level}>");
            if let Some(close_rel) = lower[tag_end + 1..].find(&close_tag) {
                let close = tag_end + 1 + close_rel;
                latest = Some(strip_tags(&before[tag_end + 1..close]).to_ascii_lowercase());
                cursor = close + close_tag.len();
                continue;
            }
        }
        cursor = tag_end + 1;
    }

    let heading = latest?;
    if heading.contains("fastboot") { Some(Method::Fastboot) }
    else if heading.contains("recovery") { Some(Method::Recovery) }
    else { None }
}

/// Infer stable/beta from the nearest preceding heading, with stable as default.
fn branch_from_heading(html: &str, offset: usize) -> String {
    let before = &html[..offset.min(html.len())];
    let lower = before.to_ascii_lowercase();
    let mut cursor = 0;
    let mut latest = String::new();

    while let Some(rel) = lower[cursor..].find("<h") {
        let start = cursor + rel;
        let Some(tag_end_rel) = lower[start..].find('>') else { break };
        let tag_end = start + tag_end_rel;
        let tag_name = lower[start + 1..tag_end].trim();
        if tag_name.starts_with('h') && tag_name[1..].chars().next().is_some_and(|c| c.is_ascii_digit()) {
            let level = tag_name[1..].chars().next().unwrap();
            let close_tag = format!("</h{level}>");
            if let Some(close_rel) = lower[tag_end + 1..].find(&close_tag) {
                let close = tag_end + 1 + close_rel;
                latest = strip_tags(&before[tag_end + 1..close]).to_ascii_lowercase();
                cursor = close + close_tag.len();
                continue;
            }
        }
        cursor = tag_end + 1;
    }

    if latest.contains("weekly") || latest.contains("beta") { "beta".into() }
    else { "stable".into() }
}

fn version_from_name(name: &str) -> String {
    let stem = name.rsplit_once('.')
        .map(|(stem, extension)| {
            if extension.eq_ignore_ascii_case("zip") || extension.eq_ignore_ascii_case("tgz") { stem }
            else { name }
        }).unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    if let Some(at) = upper.find("OS") {
        let tail = &stem[at..];
        let mut end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
            .unwrap_or(tail.len());
        let bytes = tail.as_bytes();
        for index in 1..bytes.len().saturating_sub(7) {
            if bytes[index] == b'_' && bytes[index + 1..index + 9].iter().all(u8::is_ascii_digit) {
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
    !value.is_empty() && value.len() <= 64
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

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
    fn shennong_uses_verified_fallback_when_index_has_no_matching_label() {
        let index = r#"<a href="/en/rom/xiaomi-14-pro-shennong-china-fastboot-recovery-rom/">Xiaomi 14 Pro/Ti / 14 Pro Ti Satellite China Fastboot &amp; Recovery ROM</a>"#;
        assert_eq!(
            find_device_page(index, "shennong").as_deref(),
            Some("https://xiaomirom.com/en/rom/xiaomi-14-pro-shennong-china-fastboot-recovery-rom/")
        );
        assert_eq!(
            find_device_page("<html>empty index</html>", "shennong").as_deref(),
            Some(SHENNONG_PAGE)
        );
    }

    #[test]
    fn recognizes_current_download_heading_and_filename() {
        let html = r#"<a href="/en/download/xiaomi-14-pro-shennong-stable-OS3.0.310.0.WNBCNXM/">Download OS3.0.310.0.WNBCNXM</a>"#;
        let found = anchors(html);
        assert!(found[0].1.to_ascii_lowercase().starts_with("download"));
        assert!(found[0].0.contains("/download/"));
        assert_eq!(
            version_from_name("shennong_images_OS3.0.310.0.WNBCNXM_20261010.0000.00_16.0_cn_5d49e82771.tgz"),
            "OS3.0.310.0.WNBCNXM"
        );
    }

    #[test]
    fn method_detection_uses_nearest_section_heading_not_page_title() {
        let html = r#"
            <h1>Xiaomi 14 Pro China Fastboot &amp; Recovery ROM</h1>
            <h2>Download Xiaomi 14 Pro Stable Fastboot ROM</h2>
            <a href="/en/download/fastboot-version/">Download OS3</a>
            <h2>Download Xiaomi 14 Pro Stable Recovery ROM</h2>
            <a href="/en/download/recovery-version/">Download OS3</a>
        "#;
        let links = anchors(html);
        assert_eq!(method_from_heading(html, links[0].2), Some(Method::Fastboot));
        assert_eq!(method_from_heading(html, links[1].2), Some(Method::Recovery));
    }

    #[test]
    fn official_download_does_not_depend_on_localized_caption() {
        let html = r#"
            <a href="https://bigota.d.miui.com/a/shennong-ota_full-OS3.0.1.0.WNBCNXM.zip">小米官方</a>
            <a href="https://bigota.d.miui.com/b/shennong_images_OS3.0.1.0.WNBCNXM_20261010.tgz">Official mirror</a>
            <a href="https://example.com/shennong-ota.zip">Xiaomi Server</a>
        "#;
        assert!(official_download(html, Method::Recovery).unwrap().0.ends_with(".zip"));
        assert!(official_download(html, Method::Fastboot).unwrap().0.ends_with(".tgz"));
    }

    #[test]
    fn accepts_only_safe_xiaomi_download_hosts() {
        assert!(is_xiaomi_download_url("https://bigota.d.miui.com/a.zip"));
        assert!(!is_xiaomi_download_url("https://example.com/a.zip"));
        assert!(!is_xiaomi_download_url("https://miui.com.evil.example/a.zip"));
    }
}
