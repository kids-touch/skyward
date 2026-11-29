//! XiaomiROM catalogue parsing for stable Xiaomi 14 Pro (shennong) Recovery ROMs.
//!
//! XiaomiROM is a catalogue, not the firmware signer. Its page metadata is
//! never treated as a cryptographic checksum or as proof that a package is
//! genuine. The actual archive URL must be on Xiaomi's HTTPS ROM CDN.

use anyhow::{ensure, Context, Result};

const CATALOGUE_HOST: &str = "xiaomirom.com";
const DEFAULT_PAGE: &str = "https://xiaomirom.com/en/rom/xiaomi-14-pro-shennong-china-fastboot-recovery-rom/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StableRecovery {
    pub version: String,
    /// XiaomiROM detail page for this stable Recovery release.
    pub details_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryDownload {
    pub filename: String,
    /// Direct Xiaomi CDN URL, not a XiaomiROM redirect page.
    pub url: String,
}

pub fn default_page() -> &'static str { DEFAULT_PAGE }

/// Only the intended HTTPS XiaomiROM page may be entered into the updater.
pub fn validate_catalogue_url(url: &str) -> Result<()> {
    let parsed = ureq::http::Uri::try_from(url).context("invalid XiaomiROM page URL")?;
    ensure!(parsed.scheme_str() == Some("https"), "XiaomiROM page must use HTTPS");
    ensure!(parsed.host() == Some(CATALOGUE_HOST) || parsed.host() == Some("www.xiaomirom.com"),
        "only xiaomirom.com catalogue links are supported");
    let path = parsed.path().to_ascii_lowercase();
    ensure!(path.contains("shennong") && path.contains("xiaomi-14-pro"),
        "the catalogue link is not the Xiaomi 14 Pro (shennong) page");
    Ok(())
}

/// Extract all historical stable Recovery detail pages from the catalogue.
/// The catalogue combines Fastboot, stable Recovery, and Weekly/Beta
/// sections; only anchors in the stable Recovery section are considered.
pub fn stable_recovery_history(html: &str) -> Vec<StableRecovery> {
    // Search actual heading elements, not arbitrary page text. XiaomiROM's
    // SEO metadata can mention "Stable Recovery ROM" before the visible
    // catalogue; a plain substring search starts in that metadata and sees
    // none of the release links.
    let Some(start) = heading_section_start(html, &["stable recovery rom"]) else {
        return Vec::new();
    };
    let tail = &html[start..];
    let end = next_heading_start(tail, &["weekly/beta recovery rom", "weekly / beta recovery rom"])
        .unwrap_or(tail.len());
    let section = &tail[..end];

    let mut found = Vec::new();
    for href in anchor_hrefs(section) {
        let href = decode_entities(href);
        let lower_href = href.to_ascii_lowercase();
        if !lower_href.contains("/download/") || !lower_href.contains("shennong") || !lower_href.contains("stable") {
            continue;
        }
        let Some(version) = version_in(&href) else { continue };
        // UNDCNXM is the shennong_t satellite branch; this phone is the
        // standard Xiaomi 14 Pro China (CNXM) branch.
        if !version.ends_with("CNXM") || version.contains("UNDCNXM") || version.contains("DEV") { continue; }
        let details_url = absolute_catalogue(&href);
        let item = StableRecovery { version, details_url };
        if !found.iter().any(|old: &StableRecovery| old.details_url == item.details_url) { found.push(item); }
    }
    found
}

/// Resolve a stable Recovery detail page to its Xiaomi-hosted ZIP.
/// The page includes both Recovery and Fastboot sections; only the China
/// Recovery section is read, and only direct Xiaomi CDN URLs are accepted.
pub fn recovery_download(html: &str) -> Result<RecoveryDownload> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("china recovery rom").context("detail page has no China Recovery ROM section")?;
    let tail = &html[start..];
    let lower_tail = &lower[start..];
    let end = lower_tail.find("china fastboot rom").unwrap_or(tail.len());
    let section = &tail[..end];
    let plain = strip_tags(section);
    let filename = plain.split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '.') )
        .find(|word| word.to_ascii_lowercase().ends_with(".zip") && ensure_shennong_recovery(word).is_ok())
        .map(str::to_string)
        .context("the Recovery detail page does not name a supported shennong ZIP")?;

    for href in anchor_hrefs(section) {
        let url = decode_entities(href);
        if is_xiaomi_cdn(&url) {
            return Ok(RecoveryDownload { filename, url });
        }
    }
    anyhow::bail!("the Recovery detail page has no direct Xiaomi CDN URL")
}


/// Find the content immediately after a real h1-h6 heading whose visible
/// text contains one of `needles` (case-insensitive).
fn heading_section_start(html: &str, needles: &[&str]) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(relative) = lower[cursor..].find("<h") {
        let open = cursor + relative;
        let bytes = lower.as_bytes();
        let level = *bytes.get(open + 2)?;
        if !(b'1'..=b'6').contains(&level) {
            cursor = open + 2;
            continue;
        }
        let tag_end = lower[open..].find('>')? + open;
        let close_tag = format!("</h{}", level as char);
        let close = lower[tag_end + 1..].find(&close_tag).map(|i| tag_end + 1 + i)?;
        let heading_text = strip_tags(&html[tag_end + 1..close]).to_ascii_lowercase();
        if needles.iter().any(|needle| heading_text.contains(needle)) {
            let close_end = lower[close..].find('>')? + close + 1;
            return Some(close_end);
        }
        cursor = close + close_tag.len();
    }
    None
}

/// Find the next real heading containing one of `needles` and return its
/// opening byte offset, so section parsing stops before the next catalogue.
fn next_heading_start(html: &str, needles: &[&str]) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0;
    while let Some(relative) = lower[cursor..].find("<h") {
        let open = cursor + relative;
        let bytes = lower.as_bytes();
        let level = *bytes.get(open + 2)?;
        if !(b'1'..=b'6').contains(&level) {
            cursor = open + 2;
            continue;
        }
        let tag_end = lower[open..].find('>')? + open;
        let close_tag = format!("</h{}", level as char);
        let close = lower[tag_end + 1..].find(&close_tag).map(|i| tag_end + 1 + i)?;
        let heading_text = strip_tags(&html[tag_end + 1..close]).to_ascii_lowercase();
        if needles.iter().any(|needle| heading_text.contains(needle)) {
            return Some(open);
        }
        cursor = close + close_tag.len();
    }
    None
}

/// Iterate opening `<a ...>` tags without depending on closing `</a>` tags.
/// Some XiaomiROM page templates emit malformed or nested anchor markup; a
/// missing closing tag must not hide every subsequent version entry.
fn anchor_hrefs(html: &str) -> Vec<&str> {
    let mut hrefs = Vec::new();
    let mut cursor = 0;
    let bytes = html.as_bytes();
    while cursor < bytes.len() {
        let Some(relative) = html[cursor..].find("<a") else { break };
        let open = cursor + relative;
        let name_end = open + 2;
        if bytes.get(name_end).is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>' && *b != b'/') {
            cursor = name_end;
            continue;
        }
        let Some(tag_end_relative) = html[name_end..].find('>') else { break };
        let tag_end = name_end + tag_end_relative;
        if let Some(href) = attribute(&html[open..=tag_end], "href") {
            hrefs.push(href);
        }
        cursor = tag_end + 1;
    }
    hrefs
}

fn attribute<'a>(tag: &'a str, wanted: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(i) = rest.find(wanted) {
        rest = &rest[i + wanted.len()..];
        let trimmed = rest.trim_start();
        if !trimmed.starts_with('=') { continue; }
        let value = trimmed[1..].trim_start();
        let quote = value.chars().next()?;
        if quote != '\'' && quote != '"' { continue; }
        let body = &value[quote.len_utf8()..];
        return body.find(quote).map(|end| &body[..end]);
    }
    None
}

fn strip_tags(text: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in text.chars() {
        match ch { '<' => in_tag = true, '>' => in_tag = false, _ if !in_tag => out.push(ch), _ => {} }
    }
    decode_entities(out.trim())
}

fn version_in(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i].eq_ignore_ascii_case(&b'O') && bytes[i + 1].eq_ignore_ascii_case(&b'S') && bytes[i + 2].is_ascii_digit() {
            let start = i;
            i += 3;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') { i += 1; }
            let version = text[start..i].to_ascii_uppercase();
            if version.ends_with("CNXM") { return Some(version); }
        } else { i += 1; }
    }
    None
}

fn absolute_catalogue(href: &str) -> String {
    if href.starts_with("https://") { href.to_string() }
    else if href.starts_with('/') { format!("https://{CATALOGUE_HOST}{href}") }
    else { format!("https://{CATALOGUE_HOST}/{href}") }
}

fn is_xiaomi_cdn(url: &str) -> bool {
    let Some(host) = url.strip_prefix("https://").and_then(|s| s.split('/').next()) else { return false };
    host == "bigota.d.miui.com" || host == "hugeota.d.miui.com" || host.ends_with(".miui.com")
}

pub fn ensure_xiaomi_download_url(url: &str) -> Result<()> {
    ensure!(url.starts_with("https://") && is_xiaomi_cdn(url),
        "ROM downloads must come directly from Xiaomi's HTTPS ROM CDN");
    Ok(())
}

fn decode_entities(text: &str) -> String {
    text.replace("&amp;", "&").replace("&#x2F;", "/").replace("&#47;", "/")
        .replace("&quot;", "\"").replace("&#39;", "'")
}

/// Accept shennong China Recovery ZIPs, but never the distinct shennong_t
/// satellite variant, Fastboot archives, beta packages, or other regions.
pub fn ensure_shennong_recovery(filename: &str) -> Result<()> {
    let lower = filename.to_ascii_lowercase();
    ensure!(lower.ends_with(".zip"), "the selected package is not a Recovery ZIP");
    ensure!(lower.contains("shennong"), "the package filename does not identify shennong");
    ensure!(!lower.contains("shennongt"), "the package is for the shennong_t satellite variant");
    ensure!(lower.contains("shennong-ota_full-") || lower.starts_with("miui_shennong_"),
        "the package is not a supported full shennong Recovery ROM");
    ensure!(lower.contains("cnxm"), "the package is not the China firmware variant");
    ensure!(!lower.contains("beta") && !lower.contains("weekly") && !lower.contains(".dev"),
        "beta packages cannot be installed from Recovery");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_history_keeps_stable_recovery_detail_pages_only() {
        let html = r#"
            <h2>Stable Fastboot ROM</h2>
            <a href="/en/download/xiaomi-14-pro-shennong-stable-OS3.0.310.0.WNBCNXM-fastboot/">fastboot</a>
            <h2>Stable Recovery ROM</h2>
            <a href="/en/download/xiaomi-14-pro-shennong-stable-OS3.0.310.0.WNBCNXM/">stable</a>
            <a href="/en/download/xiaomi-14-pro-shennong-stable-OS1.0.41.0.UNBCNXM/">old stable</a>
            <a href="/en/download/xiaomi-14-pro-shennongt-stable-OS1.0.5.0.UNDCNXM/">satellite</a>
            <h2>Weekly/Beta Recovery ROM</h2>
            <a href="/en/download/xiaomi-14-pro-shennong-beta-OS1.0.24.6.24.DEV/">beta</a>
        "#;
        let items = stable_recovery_history(html);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].version, "OS3.0.310.0.WNBCNXM");
        assert!(items[0].details_url.contains("/download/"));
    }

    #[test]
    fn catalogue_parser_ignores_seo_metadata_before_the_real_recovery_heading() {
        let html = r#"
            <meta name="description" content="Xiaomi Stable Recovery ROM catalogue">
            <h2>Download Xiaomi 14 Pro Stable Fastboot ROM</h2>
            <a href="/en/download/xiaomi-14-pro-shennong-stable-OS3.0.310.0.WNBCNXM/">fastboot</a>
            <h2>Download Xiaomi 14 Pro Stable Recovery ROM</h2>
            <a href="/en/download/xiaomi-14-pro-shennong-stable-OS3.0.310.0.WNBCNXM/">recovery</a>
            <h2>Download Xiaomi 14 Pro Weekly/Beta Recovery ROM</h2>
            <a href="/en/download/xiaomi-14-pro-shennong-beta-OS1.0.24.6.24.DEV/">beta</a>
        "#;
        let items = stable_recovery_history(html);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].version, "OS3.0.310.0.WNBCNXM");
    }

    #[test]
    fn catalogue_parser_handles_unclosed_anchors_and_satellite_entries() {
        let html = r#"
            <h2>Stable Recovery ROM</h2>
            <article class="release">
              <a class="download" href="/en/download/xiaomi-14-pro-shennong-stable-OS3.0.310.0.WNBCNXM/">OS3.0.310.0.WNBCNXM
              <a class="download" href="/en/download/xiaomi-14-pro-shennong-stable-OS1.0.50.0.UNBCNXM/">OS1.0.50.0.UNBCNXM
              <a class="download" href="/en/download/xiaomi-14-pro-ti-shennong-stable-OS1.0.7.0.UNDCNXM/">satellite
            </article>
            <h2>Weekly/Beta Recovery ROM</h2>
            <a href="/en/download/xiaomi-14-pro-shennong-beta-OS1.0.24.6.24.DEV/">beta
        "#;
        let items = stable_recovery_history(html);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].version, "OS3.0.310.0.WNBCNXM");
        assert_eq!(items[1].version, "OS1.0.50.0.UNBCNXM");
    }

    #[test]
    fn detail_page_resolves_only_the_recovery_zip_and_xiaomi_cdn() {
        let html = r#"
            <h2>China Recovery ROM</h2>
            Filename: shennong-ota_full-OS3.0.310.0.WNBCNXM-user-16.0-9a177484fc.zip
            <a href="https://bigota.d.miui.com/a/shennong-ota_full-OS3.0.310.0.WNBCNXM.zip">Xiaomi Server</a>
            <h2>China Fastboot ROM</h2>
            Filename: shennong_images_OS3.0.310.0.WNBCNXM.tgz
            <a href="https://bigota.d.miui.com/a/shennong_images_OS3.0.310.0.WNBCNXM.tgz">Xiaomi Server</a>
        "#;
        let item = recovery_download(html).unwrap();
        assert!(item.filename.ends_with(".zip"));
        assert!(item.url.starts_with("https://bigota.d.miui.com/"));
    }

    #[test]
    fn rejects_non_catalogue_urls_and_wrong_package_families() {
        assert!(validate_catalogue_url(DEFAULT_PAGE).is_ok());
        assert!(validate_catalogue_url("http://xiaomirom.com/rom/xiaomi-14-pro-shennong/").is_err());
        assert!(validate_catalogue_url("https://example.com/rom/xiaomi-14-pro-shennong/").is_err());
        assert!(ensure_shennong_recovery("shennong-ota_full-OS3.0.310.0.WNBCNXM.zip").is_ok());
        assert!(ensure_shennong_recovery("miui_SHENNONG_OS1.0.41.0.UNBCNXM.zip").is_ok());
        assert!(ensure_shennong_recovery("miui_SHENNONGT_OS1.0.5.0.UNDCNXM.zip").is_err());
        assert!(ensure_shennong_recovery("ishtar-ota_full-rom.zip").is_err());
        assert!(ensure_shennong_recovery("shennong_images.tgz").is_err());
        assert!(ensure_shennong_recovery("miui_SHENNONG_OS1.0.24.6.24.DEV.zip").is_err());
    }
}
