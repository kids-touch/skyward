//! Xiaomi Recovery ROM history from XiaomiFirmwareUpdater's public RSS
//! catalogue. The catalogue is community-maintained; payloads are accepted
//! only when their download host belongs to Xiaomi's miui.com domain.

use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use roxmltree::Document;
use serde::Deserialize;

const RSS: &str = "https://api.github.com/repos/XiaomiFirmwareUpdater/miui-updates-tracker/contents/rss/{codename}.xml?ref=master";
const DEVICES: &str = "https://api.github.com/repos/XiaomiFirmwareUpdater/miui-updates-tracker/contents/rss?per_page=1000";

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

#[derive(Deserialize)]
struct DeviceFile { name: String }

#[derive(Deserialize)]
struct GithubFile {
    content: Option<String>,
    encoding: Option<String>,
    message: Option<String>,
}

/// Return device codenames for which the public RSS catalogue has a feed.
pub fn devices(agent: &ureq::Agent) -> Result<Vec<String>> {
    let mut response = agent.get(DEVICES).call().context("ask XiaomiFirmwareUpdater for its RSS device list")?;
    ensure!(response.status().is_success(), "XiaomiFirmwareUpdater answered {}", response.status());
    let files: Vec<DeviceFile> = serde_json::from_str(&response.body_mut().read_to_string().context("read RSS device list")?)
        .context("parse RSS device list")?;
    let mut names: Vec<_> = files.into_iter().filter_map(|f| f.name.strip_suffix(".xml").map(str::to_owned))
        .filter(|name| valid_codename(name)).collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Fetch all historical ROMs for a device. Fastboot archives are represented
/// in the result for display, but callers must never send them to the OTA
/// recovery installer; only `Method::Recovery` may be installed there.
pub fn history(agent: &ureq::Agent, codename: &str) -> Result<Vec<Rom>> {
    ensure!(valid_codename(codename), "invalid device codename {codename:?}");
    // Use the GitHub Contents API instead of raw.githubusercontent.com.
    // The latter is frequently unreachable on recovery networks even when
    // api.github.com (already used for the device index) is reachable.
    let url = RSS.replace("{codename}", codename);
    let mut response = agent.get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("ask GitHub for {codename}'s ROM history"))?;
    ensure!(response.status().is_success(), "GitHub answered {}", response.status());
    let body = response.body_mut().read_to_string().context("read GitHub ROM history response")?;
    let file: GithubFile = serde_json::from_str(&body).context("parse GitHub ROM history response")?;
    ensure!(file.encoding.as_deref() == Some("base64"), "GitHub did not return base64 ROM history content: {}", file.message.as_deref().unwrap_or("unknown response"));
    let encoded = file.content.context("GitHub ROM history response has no content (the file may exceed the API size limit)")?;
    let compact: String = encoded.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(compact)
        .context("decode GitHub ROM history content")?;
    let xml = String::from_utf8(bytes).context("ROM history feed is not UTF-8")?;
    parse_history(&xml, codename)
}

fn parse_history(xml: &str, codename: &str) -> Result<Vec<Rom>> {
    let doc = Document::parse(xml).context("parse ROM history RSS")?;
    let mut found = Vec::new();
    for item in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let text = |tag: &str| item.children().find(|n| n.has_tag_name(tag)).and_then(|n| n.text()).map(str::trim).filter(|s| !s.is_empty());
        let title = text("title").unwrap_or_default();
        let link_raw = text("link").unwrap_or_default();
        let link = link_raw.strip_prefix("http://").map(|rest| format!("https://{rest}")).unwrap_or_else(|| link_raw.to_string());
        let description = text("description").unwrap_or_default();
        let lower_title = title.to_ascii_lowercase();
        let method = if lower_title.contains("fastboot") { Method::Fastboot } else { Method::Recovery };
        let Some(filename) = link.rsplit('/').find(|s| !s.is_empty()) else { continue };
        if !filename.to_ascii_lowercase().ends_with(if method == Method::Fastboot { ".tgz" } else { ".zip" })
            || !is_xiaomi_download_url(&link) || !filename.to_ascii_lowercase().contains(&codename.to_ascii_lowercase()) {
            continue;
        }
        let version_value = html_field(description, "Version");
        let version = version_value.as_deref().unwrap_or_default().split('|').next().unwrap_or_default().trim().to_string();
        let branch = (if lower_title.contains("public beta") || version.contains(".DEV") { "beta" }
            else if lower_title.contains("weekly") { "weekly" } else { "stable" }).to_string();
        let region = title.rsplit_once("update for ").map(|(_, v)| v.trim().to_string());
        let android = version_value.and_then(|v| v.split_once('|').map(|(_, a)| format!("Android {}", a.trim())));
        let entry = Rom {
            name: filename.to_string(), version, url: link.clone(), method, branch,
            region, android, size: html_field(description, "Size"), md5: html_field(description, "MD5"),
            released: text("pubDate").map(str::to_owned),
        };
        if !found.iter().any(|r: &Rom| r.url == entry.url) { found.push(entry); }
    }
    if found.is_empty() { bail!("no Xiaomi-hosted ROM packages found for {codename}; the feed may be empty or unavailable"); }
    // Preserve the feed order: the tracker publishes entries newest first,
    // while lexically sorting RFC-822 dates would misorder day/month names.
    Ok(found)
}

/// Read a plain-text value that follows a bold label in the RSS description.
/// The tracker emits descriptions as HTML inside an XML element.
fn html_field(html: &str, label: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("<b>{}:</b>", label.to_ascii_lowercase());
    let (start, end_label) = if let Some(at) = lower.find(&needle) { (at, needle.len()) } else {
        let plain = format!("<b>{}</b>", label.to_ascii_lowercase());
        (lower.find(&plain)?, plain.len())
    };
    let start = start + end_label;
    let rest = &html[start..];
    let end = rest.to_ascii_lowercase().find("<b>").unwrap_or(rest.len());
    let value = rest[..end].replace("<br>", " ").replace("<br/>", " ").replace("<br />", " ")
        .replace("&nbsp;", " ").replace("&amp;", "&").trim().trim_matches(':').trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn valid_codename(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Accept HTTPS links on miui.com itself or a subdomain, with no userinfo,
/// non-standard port, or fragment. This prevents lookalike hosts and URLs
/// that smuggle credentials into the authority component.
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
    fn parses_only_xiaomi_hosted_packages_and_keeps_recovery_metadata() {
        let xml = r#"<?xml version="1.0"?><rss><channel><item>
          <title>New Stable update for Xiaomi 14 China</title>
          <link>https://bigota.d.miui.com/OS3/shennong-ota_full-OS3.0.1.0.WNBCNXM-user.zip</link>
          <pubDate>Sat, 29 Nov 2026 00:00:00 +0000</pubDate>
          <description><![CDATA[<b>Version:</b> OS3.0.1.0.WNBCNXM | 16<br/><b>Size:</b> 7.1 GB<br/><b>MD5:</b> abcdef0123456789abcdef0123456789]]></description>
        </item><item><title>New Stable update for Xiaomi 14 Global</title><link>https://example.com/shennong-ota_full.zip</link><description>bad</description></item></channel></rss>"#;
        let roms = parse_history(xml, "shennong").unwrap();
        assert_eq!(roms.len(), 1);
        assert_eq!(roms[0].version, "OS3.0.1.0.WNBCNXM");
        assert_eq!(roms[0].method, Method::Recovery);
        assert_eq!(roms[0].md5.as_deref(), Some("abcdef0123456789abcdef0123456789"));
    }
}
