//! Update checking against GitHub Releases.
//!
//! GoofyCam 0.1.0 ships with update capability from day one: a discreet
//! "Check for updates" link in the status bar fetches
//! `GET /repos/{owner}/{repo}/releases/latest`, compares the `vX.Y.Z` tag
//! with the running version, and reports via the status bar. When a newer
//! release exists it offers to open the release page in the default browser.
//! Offline / repo-not-yet-published failures are quiet and non-fatal.

use std::process::Command;

/// Current app version (single source of truth: Cargo.toml).
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub owner/repo for release lookups. Update once the public repo exists.
const OWNER: &str = "paranyx";
const REPO: &str = "goofycam";

pub(crate) enum UpdateOutcome {
    UpToDate,
    Available { version: String, url: String },
    Failed(String),
}

/// Parse `v1.2.3` / `1.2.3` into a comparable tuple.
fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let t = tag.trim();
    // Strip at most one leading v/V: "vv1.2.3" is not a version.
    let t = t
        .strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t);
    let mut it = t.split('.');
    let major: u32 = it.next()?.parse().ok()?;
    let minor: u32 = it.next()?.parse().ok()?;
    let patch_raw = it.next()?;
    // Strip any pre-release/build suffix on the patch component.
    let patch_str: String = patch_raw
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let patch: u32 = patch_str.parse().ok()?;
    Some((major, minor, patch))
}

fn is_newer(remote: &str, local: &str) -> bool {
    match (parse_semver(remote), parse_semver(local)) {
        (Some(r), Some(l)) => r > l,
        _ => false,
    }
}

fn read_hex4<I: Iterator<Item = char>>(chars: &mut I) -> Option<u16> {
    let mut v: u16 = 0;
    for _ in 0..4 {
        v = (v << 4) | (chars.next()?.to_digit(16)? as u16);
    }
    Some(v)
}

/// Extract a top-level string field (no external JSON dep; the GitHub
/// payload is flat enough — we only need tag_name / html_url).
fn json_string_field(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let idx = json.find(&pat)?;
    let rest = &json[idx + pat.len()..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = rest[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('b') => out.push('\u{8}'),
                Some('f') => out.push('\u{c}'),
                Some('u') => {
                    // \uXXXX, with surrogate-pair decoding. Invalid hex or
                    // unpaired surrogates reject the field (quiet failure)
                    // rather than leaking a literal "u0041" into the
                    // version/URL.
                    let hi = read_hex4(&mut chars)?;
                    if (0xD800..0xDC00).contains(&hi) {
                        if chars.next() != Some('\\') || chars.next() != Some('u') {
                            return None;
                        }
                        let lo = read_hex4(&mut chars)?;
                        if !(0xDC00..0xE000).contains(&lo) {
                            return None;
                        }
                        let c = 0x10000 + (((hi as u32 - 0xD800) << 10) + (lo as u32 - 0xDC00));
                        out.push(char::from_u32(c)?);
                    } else if (0xDC00..0xE000).contains(&hi) {
                        return None; // lone low surrogate
                    } else {
                        out.push(char::from_u32(hi as u32)?);
                    }
                }
                Some(other) => out.push(other),
                None => return None,
            },
            c => out.push(c),
        }
    }
    None
}

/// Blocking HTTPS GET via WinHTTP is avoided; shell out to PowerShell's
/// Invoke-RestMethod? No — use curl.exe (ships with Windows 10 1903+).
fn fetch_latest_release_json() -> Result<String, String> {
    let url = format!(
        "https://api.github.com/repos/{OWNER}/{REPO}/releases/latest"
    );
    let out = Command::new("curl.exe")
        .args([
            "-sSL",
            "--max-time",
            "8",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: GoofyCam-Updater",
            &url,
        ])
        .output()
        .map_err(|e| format!("curl unavailable ({e})"))?;
    if !out.status.success() {
        return Err(format!("request failed ({})", out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| "bad response encoding".to_string())
}

/// Classify a fetched release payload. A *newer* tag whose download URL
/// couldn't be extracted is a failure, not "up to date" — otherwise the
/// user is told they're current while a release sits unreachable on GitHub.
fn classify_release(tag: Option<&str>, url: Option<&str>, local: &str) -> UpdateOutcome {
    match (tag, url) {
        (Some(tag), Some(url)) if is_newer(tag, local) => UpdateOutcome::Available {
            version: tag.trim_start_matches(['v', 'V']).to_string(),
            url: url.to_string(),
        },
        (Some(tag), _) if !is_newer(tag, local) => UpdateOutcome::UpToDate,
        _ => UpdateOutcome::Failed("unexpected response from GitHub".into()),
    }
}

/// Full check (blocking; call from a worker thread).
pub(crate) fn check_for_updates() -> UpdateOutcome {
    match fetch_latest_release_json() {
        Ok(json) => {
            let tag = json_string_field(&json, "tag_name");
            let url = json_string_field(&json, "html_url");
            classify_release(tag.as_deref(), url.as_deref(), VERSION)
        }
        Err(e) => UpdateOutcome::Failed(e),
    }
}

/// Open a URL in the default browser (best effort).
pub(crate) fn open_url(url: &str) {
    let _ = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_compare() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(is_newer("v0.1.1-beta", "0.1.0"));
        assert!(!is_newer("junk", "0.1.0"));
    }

    #[test]
    fn field_parse() {
        let j = r#"{"tag_name":"v0.2.0","html_url":"https://example.test/r"}"#;
        assert_eq!(json_string_field(j, "tag_name").as_deref(), Some("v0.2.0"));
        assert_eq!(
            json_string_field(j, "html_url").as_deref(),
            Some("https://example.test/r")
        );
    }

    #[test]
    fn semver_edge_cases() {
        // Missing/empty components are unparseable -> never "newer".
        assert!(!is_newer("v1.2", "0.1.0"));
        assert!(!is_newer("1.2.", "0.1.0"));
        assert!(!is_newer("", "0.1.0"));
        // At most one leading v/V; "vv" is not a version.
        assert!(is_newer("V1.2.3", "1.2.2"));
        assert!(!is_newer("vv1.2.3", "0.1.0"));
        // Whitespace tolerated; build/extra components ignored.
        assert!(is_newer("  v1.0.0  ", "0.9.9"));
        assert!(is_newer("1.0.0+build5", "0.9.9"));
        assert!(is_newer("1.0.0.4", "0.9.9"));
        // Pre-release suffix on patch compares by patch number.
        assert!(!is_newer("1.0.0-rc.1", "1.0.0"));
        assert!(is_newer("1.0.1-rc.1", "1.0.0"));
        // Overflow / junk / unparseable local: never newer, never panics.
        assert!(!is_newer("99999999999.0.0", "0.1.0"));
        assert!(!is_newer("v1.2.x", "0.1.0"));
        assert!(!is_newer("v9.9.9", "dev"));
    }

    #[test]
    fn newer_tag_without_url_is_not_up_to_date() {
        // Regression: (Some(newer tag), None) previously fell into the
        // UpToDate arm even though a newer release existed.
        assert!(matches!(
            classify_release(Some("v9.9.9"), None, "0.1.0"),
            UpdateOutcome::Failed(_)
        ));
        assert!(matches!(
            classify_release(Some("v9.9.9"), Some("https://example.test/r"), "0.1.0"),
            UpdateOutcome::Available { .. }
        ));
        assert!(matches!(
            classify_release(Some("v0.1.0"), None, "0.1.0"),
            UpdateOutcome::UpToDate
        ));
        assert!(matches!(
            classify_release(None, None, "0.1.0"),
            UpdateOutcome::Failed(_)
        ));
        // Available version string has the v/V prefix stripped.
        match classify_release(Some("V1.2.3"), Some("u"), "0.1.0") {
            UpdateOutcome::Available { version, .. } => assert_eq!(version, "1.2.3"),
            _ => panic!("expected Available"),
        }
    }

    #[test]
    fn field_parse_unicode_escapes() {
        // \uXXXX (incl. surrogate pairs) must decode, not leak a literal 'u'.
        let j = r#"{"tag_name":"v1.2.3","html_url":"https://example.test/caf\u00e9/\ud83c\udfa5"}"#;
        assert_eq!(
            json_string_field(j, "html_url").as_deref(),
            Some("https://example.test/café/🎥")
        );
        // Lone/invalid surrogates and bad hex reject the field.
        assert_eq!(json_string_field(r#"{"k":"\ud83cX"}"#, "k"), None);
        assert_eq!(json_string_field(r#"{"k":"\ud83c"}"#, "k"), None);
        assert_eq!(json_string_field(r#"{"k":"\u00zz"}"#, "k"), None);
        assert_eq!(json_string_field(r#"{"k":"\udfa5"}"#, "k"), None);
    }
}
