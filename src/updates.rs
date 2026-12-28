//! GitHub release check for the About tab.
//!
//! Blocking: `check` spawns `curl` and waits for it. Call it only from a
//! worker thread, never from the GUI thread. No token is used or embedded.

use std::process::Command;
#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const REPO: &str = "IKitKatt/clip-chopper-rs";
pub const API_URL: &str = "https://api.github.com/repos/IKitKatt/clip-chopper-rs/releases";
pub const RELEASES_URL: &str = "https://github.com/IKitKatt/clip-chopper-rs/releases";
pub const REQUEST_TIMEOUT_SECS: u64 = 10;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_PAGES: usize = 10;
pub const PER_PAGE: usize = 30;

/// A newer GitHub release than the running build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub url: String,
}

#[derive(Debug, PartialEq)]
struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

fn parse_core(s: &str) -> Option<[u64; 3]> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let mut core = [0u64; 3];
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        core[i] = part.parse().ok()?;
    }
    Some(core)
}

fn parse_pre(s: &str) -> Option<Vec<String>> {
    if s.is_empty() {
        return None;
    }
    let ids: Vec<&str> = s.split('.').collect();
    for id in &ids {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        if id.bytes().all(|b| b.is_ascii_digit()) && id.len() > 1 && id.starts_with('0') {
            return None;
        }
    }
    Some(ids.iter().map(|s| s.to_string()).collect())
}

/// Strict `v<major>.<minor>.<patch>[-pre]` tag (no build metadata, no slash).
fn parse_tag(tag: &str) -> Option<Version> {
    if !(2..=128).contains(&tag.len()) || !tag.starts_with('v') || tag.contains('+') || tag.contains('/') {
        return None;
    }
    let rest = &tag[1..];
    let (core, pre) = match rest.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (rest, None),
    };
    let core = parse_core(core)?;
    let pre = match pre {
        Some(p) => parse_pre(p)?,
        None => Vec::new(),
    };
    Some(Version { core, pre })
}

fn parse_version(version: &str) -> Option<Version> {
    parse_tag(&format!("v{version}"))
}

/// Semver precedence: numeric core, then prerelease (release > prerelease),
/// identifier-by-identifier (numeric < alphanumeric, shorter < longer).
fn compare(a: &Version, b: &Version) -> std::cmp::Ordering {
    match a.core.cmp(&b.core) {
        std::cmp::Ordering::Equal => {},
        ord => return ord,
    }
    match (a.pre.is_empty(), b.pre.is_empty()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        (false, false) => {
            for (x, y) in a.pre.iter().zip(&b.pre) {
                let ord = if x.bytes().all(|c| c.is_ascii_digit()) && y.bytes().all(|c| c.is_ascii_digit()) {
                    x.parse::<u64>().unwrap_or(0).cmp(&y.parse::<u64>().unwrap_or(0))
                } else if x.bytes().all(|c| c.is_ascii_digit()) {
                    std::cmp::Ordering::Less
                } else if y.bytes().all(|c| c.is_ascii_digit()) {
                    std::cmp::Ordering::Greater
                } else {
                    x.cmp(y)
                };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            a.pre.len().cmp(&b.pre.len())
        }
    }
}

fn release_url(tag: &str) -> String {
    format!("https://github.com/{REPO}/releases/tag/{tag}")
}

/// Extract a candidate from one release entry, or `None` if it is not a
/// published, valid release for the requested channel. `draft` and
/// `prerelease` must be present booleans (missing fields are rejected).
fn entry_release(entry: &serde_json::Value, include_prerelease: bool) -> Option<(Version, String)> {
    if entry.get("draft")?.as_bool()? != false {
        return None;
    }
    let pre = entry.get("prerelease")?.as_bool()?;
    if !include_prerelease && (pre || parse_tag(entry.get("tag_name")?.as_str()?)?.is_prerelease()) {
        return None;
    }
    let tag = entry.get("tag_name")?.as_str()?;
    let version = parse_tag(tag)?;
    Some((version, tag.to_string()))
}

/// Pick the highest valid release strictly newer than `current`.
fn select(entries: &[serde_json::Value], include_prerelease: bool, current: &Version) -> Option<Release> {
    let mut best: Option<(Version, String)> = None;
    for entry in entries {
        if let Some(candidate) = entry_release(entry, include_prerelease) {
            if compare(&candidate.0, current) == std::cmp::Ordering::Greater
                && best.as_ref().map_or(true, |b| compare(&candidate.0, &b.0) == std::cmp::Ordering::Greater)
            {
                best = Some(candidate);
            }
        }
    }
    best.map(|(_, tag)| Release { url: release_url(&tag), tag })
}

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-q", "-fsS", "--proto", "=https", "--proto-redir", "=https",
        "--max-time", &REQUEST_TIMEOUT_SECS.to_string(),
        "--max-filesize", &MAX_RESPONSE_BYTES.to_string(),
        "-H", "Accept: application/vnd.github+json",
        "-H", "User-Agent: clip-chopper-rs",
        "-H", "X-GitHub-Api-Version: 2022-11-28",
        url,
    ]);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, same pattern as media.rs
    let out = cmd.output().map_err(|e| format!("update check failed to run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("update check request failed (curl exit {})", out.status));
    }
    if out.stdout.len() > MAX_RESPONSE_BYTES {
        return Err("update check response too large".to_string());
    }
    Ok(out.stdout)
}

/// Check GitHub Releases for a newer release than `env!("CARGO_PKG_VERSION")`.
/// Both channels paginate the releases array: `/releases/latest` returns
/// HTTP 404 for a repo with no releases, so it cannot distinguish "none".
/// Returns `Ok(None)` when the array is empty or has no newer release.
pub fn check(include_prerelease: bool) -> Result<Option<Release>, String> {
    let current = parse_version(env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| format!("current version {} is not a valid version", env!("CARGO_PKG_VERSION")))?;

    let mut entries = Vec::new();
    for page in 1..=MAX_PAGES {
        let body = fetch(&format!("{API_URL}?per_page={PER_PAGE}&page={page}"))?;
        let page_entries = serde_json::from_slice::<Vec<serde_json::Value>>(&body)
            .map_err(|e| format!("invalid release list: {e}"))?;
        if page_entries.is_empty() {
            break;
        }
        entries.extend(page_entries);
        if entries.len() >= PER_PAGE && page == MAX_PAGES {
            return Err("release list incomplete".to_string());
        }
    }
    Ok(select(&entries, include_prerelease, &current))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(tag: &str, draft: bool, pre: bool) -> serde_json::Value {
        json!({"tag_name": tag, "draft": draft, "prerelease": pre})
    }

    #[test]
    fn empty_list_has_no_release() {
        let current = parse_version("2.3.0").unwrap();
        assert_eq!(select(&[], true, &current), None);
        assert_eq!(select(&[], false, &current), None);
    }

    #[test]
    fn malformed_and_invalid_tags_are_skipped() {
        let current = parse_version("2.3.0").unwrap();
        let entries = [json!("bad"), entry("v2.3", false, false), entry("v2.03.0", false, false),
            entry("v2.4.0+build", false, false), entry("v2.4.0/other", false, false)];
        assert_eq!(select(&entries, true, &current), None);
    }

    #[test]
    fn draft_and_missing_flags_are_skipped() {
        let current = parse_version("2.3.0").unwrap();
        let entries = [
            entry("v2.4.0", true, false),
            entry("v2.4.0", false, true),
            json!({"tag_name": "v2.4.0", "draft": false}),
            json!({"tag_name": "v2.4.0", "prerelease": false}),
        ];
        assert_eq!(select(&entries, false, &current), None);
        assert_eq!(select(&entries, true, &current).unwrap().tag, "v2.4.0");
    }

    #[test]
    fn stable_ignores_prerelease_preview_picks_highest() {
        let current = parse_version("2.3.0").unwrap();
        let entries = [entry("v2.4.0-rc.10", false, true), entry("v2.4.0-rc.2", false, true),
            entry("v2.5.0", false, false)];
        assert_eq!(select(&entries, false, &current).unwrap().tag, "v2.5.0");
        let preview_only = [entry("v2.4.0-rc.10", false, true), entry("v2.4.0-rc.2", false, true)];
        assert_eq!(select(&preview_only, true, &current).unwrap().tag, "v2.4.0-rc.10");
    }

    #[test]
    fn only_strictly_newer_is_offered_and_url_is_safe() {
        let current = parse_version("2.3.0").unwrap();
        assert_eq!(select(&[entry("v2.3.0", false, false)], false, &current), None);
        assert_eq!(select(&[entry("v2.2.0", false, false)], false, &current), None);
        let newer = select(&[entry("v2.4.0", false, false)], false, &current).unwrap();
        assert_eq!(newer.url, "https://github.com/IKitKatt/clip-chopper-rs/releases/tag/v2.4.0");
    }

    #[test]
    fn version_comparison_follows_semver() {
        let a = parse_version("2.3.0-rc.2").unwrap();
        let b = parse_version("2.3.0-rc.10").unwrap();
        assert_eq!(compare(&a, &b), std::cmp::Ordering::Less);
        assert_eq!(compare(&b, &parse_version("2.3.0").unwrap()), std::cmp::Ordering::Less);
        assert_eq!(parse_tag("v2.3.0-rc.01"), None);
    }
}
