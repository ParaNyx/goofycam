//! Update checking and in-app installation from GitHub Releases.
//!
//! The latest-release payload is inspected for its direct `GoofyCam.exe`
//! asset. When the user confirms an install, GoofyCam downloads that asset,
//! verifies its SHA-256 digest and `--version`, launches a detached PowerShell
//! helper, and exits. The helper waits for this process to release the EXE,
//! backs it up, moves the verified download into place, relaunches GoofyCam,
//! restores the backup on failure, and finishes cleanup.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Current app version (single source of truth: Cargo.toml).
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub owner/repo for release lookups.
const OWNER: &str = "paranyx";
const REPO: &str = "goofycam";
const ASSET_NAME: &str = "GoofyCam.exe";

#[derive(Debug, Clone)]
pub(crate) struct ReleaseAsset {
    pub(crate) name: String,
    pub(crate) download_url: String,
    pub(crate) size: Option<u64>,
    /// SHA-256 from GitHub's asset digest field (preferred verification).
    pub(crate) digest_sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum UpdateOutcome {
    UpToDate,
    Available {
        version: String,
        release_url: String,
        asset: Option<ReleaseAsset>,
    },
    Failed(String),
}

/// SHA-256 implementation used only for downloaded update verification.
///
/// The application deliberately adds no crypto dependency for this small,
/// well-contained operation. The implementation is exercised against the
/// standard NIST test vectors in this module's tests.
mod sha256 {
    use std::io::Read;
    use std::path::Path;

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    pub(crate) struct Sha256 {
        state: [u32; 8],
        buffer: [u8; 64],
        buffer_len: usize,
        total_len: u64,
    }

    impl Default for Sha256 {
        fn default() -> Self {
            Self {
                state: [
                    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
                ],
                buffer: [0; 64],
                buffer_len: 0,
                total_len: 0,
            }
        }
    }

    impl Sha256 {
        pub(crate) fn update(&mut self, mut data: &[u8]) {
            self.total_len = self.total_len.wrapping_add(data.len() as u64);
            if self.buffer_len > 0 {
                let take = (64 - self.buffer_len).min(data.len());
                self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
                self.buffer_len += take;
                data = &data[take..];
                if self.buffer_len == 64 {
                    let block = self.buffer;
                    self.compress(&block);
                    self.buffer_len = 0;
                }
            }
            while data.len() >= 64 {
                let (block, rest) = data.split_at(64);
                let mut b = [0u8; 64];
                b.copy_from_slice(block);
                self.compress(&b);
                data = rest;
            }
            if !data.is_empty() {
                self.buffer[..data.len()].copy_from_slice(data);
                self.buffer_len = data.len();
            }
        }

        pub(crate) fn finalize(mut self) -> [u8; 32] {
            let bit_len = self.total_len.wrapping_mul(8);
            self.update(&[0x80]);
            while self.buffer_len != 56 {
                self.update(&[0]);
            }
            // total_len was mutated by padding updates; use the saved length.
            let len_bytes = bit_len.to_be_bytes();
            // Feed length bytes without letting update() miscount conceptually:
            // update() only maintains buffer state needed for the final block.
            for &byte in &len_bytes {
                self.buffer[self.buffer_len] = byte;
                self.buffer_len += 1;
                if self.buffer_len == 64 {
                    let block = self.buffer;
                    self.compress(&block);
                    self.buffer_len = 0;
                }
            }
            let mut out = [0u8; 32];
            for (i, word) in self.state.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
            }
            out
        }

        fn compress(&mut self, block: &[u8; 64]) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    block[i * 4],
                    block[i * 4 + 1],
                    block[i * 4 + 2],
                    block[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }

            let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
                self.state[0], self.state[1], self.state[2], self.state[3],
                self.state[4], self.state[5], self.state[6], self.state[7],
            );
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let temp1 = h
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(maj);

                h = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }
            self.state[0] = self.state[0].wrapping_add(a);
            self.state[1] = self.state[1].wrapping_add(b);
            self.state[2] = self.state[2].wrapping_add(c);
            self.state[3] = self.state[3].wrapping_add(d);
            self.state[4] = self.state[4].wrapping_add(e);
            self.state[5] = self.state[5].wrapping_add(f);
            self.state[6] = self.state[6].wrapping_add(g);
            self.state[7] = self.state[7].wrapping_add(h);
        }
    }

    pub(crate) fn digest_hex(data: &[u8]) -> String {
        let mut h = Sha256::default();
        h.update(data);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(crate) fn file_hex(path: &Path) -> Result<String, String> {
        let mut file = std::fs::File::open(path)
            .map_err(|e| format!("could not open downloaded update ({e})"))?;
        let mut h = Sha256::default();
        let mut buf = [0u8; 8192];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("could not read downloaded update ({e})"))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

/// Parse `v1.2.3` / `1.2.3` into a comparable tuple.
fn parse_semver(tag: &str) -> Option<(u32, u32, u32)> {
    let t = tag.trim();
    let t = t
        .strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t);
    let mut it = t.split('.');
    let major: u32 = it.next()?.parse().ok()?;
    let minor: u32 = it.next()?.parse().ok()?;
    let patch_raw = it.next()?;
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

/// Skip one JSON value beginning at `start`, returning the offset just past it.
fn skip_json_value(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    match bytes[i] {
        b'"' => {
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'"' => return Some(i + 1),
                    _ => i += 1,
                }
            }
            None
        }
        b'{' => {
            i += 1;
            loop {
                i = skip_json_value(s, i)?;
                while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b':' {
                    i = skip_json_value(s, i + 1)?;
                    while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
                        i += 1;
                    }
                }
                if i < bytes.len() && bytes[i] == b'}' {
                    return Some(i + 1);
                }
                if i >= bytes.len() {
                    return None;
                }
            }
        }
        b'[' => {
            i += 1;
            loop {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b']' {
                    return Some(i + 1);
                }
                i = skip_json_value(s, i)?;
                while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b']' {
                    return Some(i + 1);
                }
                if i >= bytes.len() {
                    return None;
                }
            }
        }
        _ => {
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']' | b':' )
                && !bytes[i].is_ascii_whitespace()
            {
                i += 1;
            }
            Some(i)
        }
    }
}

/// Extract a string field within a bounded JSON object slice.
fn json_string_field_in(json: &str, key: &str) -> Option<String> {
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
                        return None;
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

/// Extract a string field (no external JSON dependency).
fn json_string_field(json: &str, key: &str) -> Option<String> {
    json_string_field_in(json, key)
}

/// Extract an unsigned numeric field from the first matching key in `json`.
fn json_u64_field(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\"");
    let idx = json.find(&pat)?;
    let rest = &json[idx + pat.len()..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit()))
        .unwrap_or(rest.len());
    rest[..end].parse::<u64>().ok()
}

/// Extract the direct EXE asset from a GitHub latest-release payload.
/// The asset object is bounded by its matching braces so fields such as
/// `size`, `browser_download_url`, and `digest` come from that asset—not
/// from another asset or an earlier object in the payload.
fn parse_release_asset(json: &str) -> Option<ReleaseAsset> {
    let assets_key = "\"assets\"";
    let assets_at = json.find(assets_key)?;
    let array_start = json[assets_at..].find('[')? + assets_at;
    let mut pos = array_start + 1;
    loop {
        while pos < json.len()
            && (json.as_bytes()[pos].is_ascii_whitespace() || json.as_bytes()[pos] == b',')
        {
            pos += 1;
        }
        if pos >= json.len() || json.as_bytes()[pos] == b']' {
            return None;
        }
        if json.as_bytes()[pos] != b'{' {
            return None;
        }
        let obj_start = pos;
        let obj_end = skip_json_value(json, obj_start)?;
        let object = &json[obj_start..obj_end];
        if json_string_field_in(object, "name").as_deref() == Some(ASSET_NAME) {
            let download_url = json_string_field_in(object, "browser_download_url")?;
            let digest = json_string_field_in(object, "digest");
            let digest_sha256 = digest.and_then(|d| {
                let d = d.trim();
                d.strip_prefix("sha256:")
                    .map(|v| v.trim().to_ascii_lowercase())
                    .filter(|v| v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit()))
            });
            return Some(ReleaseAsset {
                name: ASSET_NAME.to_string(),
                download_url,
                size: json_u64_field(object, "size"),
                digest_sha256,
            });
        }
        pos = obj_end;
    }
}

fn fetch_latest_release_json() -> Result<String, String> {
    let url = format!("https://api.github.com/repos/{OWNER}/{REPO}/releases/latest");
    let out = Command::new("curl.exe")
        .args([
            "-sSL",
            "--fail",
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

fn classify_release(
    tag: Option<&str>,
    release_url: Option<&str>,
    asset: Option<ReleaseAsset>,
    local: &str,
) -> UpdateOutcome {
    match (tag, release_url) {
        (Some(tag), Some(url)) if is_newer(tag, local) => UpdateOutcome::Available {
            version: tag.trim_start_matches(['v', 'V']).to_string(),
            release_url: url.to_string(),
            asset,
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
            let asset = parse_release_asset(&json);
            classify_release(tag.as_deref(), url.as_deref(), asset, VERSION)
        }
        Err(e) => UpdateOutcome::Failed(e),
    }
}

/// Open a URL in the default browser (best effort; retained as fallback).
pub(crate) fn open_url(url: &str) {
    let _ = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
}

fn curl_download(url: &str, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create the update folder ({e})"))?;
    }
    let _ = std::fs::remove_file(dest);
    let dest_s = dest.to_string_lossy().into_owned();
    let out = Command::new("curl.exe")
        .args([
            "-sSL",
            "--fail",
            "--max-time",
            "120",
            "-H",
            "Accept: application/octet-stream",
            "-H",
            "User-Agent: GoofyCam-Updater",
            "-o",
            &dest_s,
            url,
        ])
        .output()
        .map_err(|e| format!("curl unavailable ({e})"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(dest);
        return Err(format!("download failed ({})", out.status));
    }
    Ok(())
}

fn expected_download_name(version: &str) -> String {
    // A caller/reader-specific suffix makes simultaneous update attempts
    // unlikely to collide. Process IDs are available without another dep.
    let mut hasher = DefaultHasher::new();
    std::time::SystemTime::now().hash(&mut hasher);
    format!(
        "GoofyCam-update-{version}-{}.exe",
        hasher.finish() % 1_000_000_000
    )
}

fn current_exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("could not locate the running GoofyCam EXE ({e})"))
}

/// Download, verify, and stage an update. Returns the verified staged file.
/// This does not replace the running EXE; `install_staged_update` does that
/// through a detached helper after this process exits.
pub(crate) fn download_and_verify_update(
    asset: &ReleaseAsset,
    expected_version: &str,
) -> Result<PathBuf, String> {
    let exe = current_exe_path()?;
    let dir = exe
        .parent()
        .ok_or_else(|| "current EXE has no parent folder".to_string())?
        .join(".goofycam-update");
    let staged = dir.join(expected_download_name(expected_version));
    curl_download(&asset.download_url, &staged)?;

    if let Some(expected_size) = asset.size {
        let actual = std::fs::metadata(&staged)
            .map_err(|e| format!("downloaded update is missing ({e})"))?
            .len();
        if actual != expected_size {
            let _ = std::fs::remove_file(&staged);
            return Err(format!(
                "downloaded update has the wrong size ({actual} bytes, expected {expected_size})"
            ));
        }
    }

    if let Some(expected_hash) = &asset.digest_sha256 {
        let actual_hash = sha256::file_hex(&staged)?;
        if !actual_hash.eq_ignore_ascii_case(expected_hash) {
            let _ = std::fs::remove_file(&staged);
            return Err("downloaded update failed SHA-256 verification".to_string());
        }
    }

    // Verify the candidate really is a runnable GoofyCam build rather than,
    // for example, an HTML error page with a .exe name.
    let probe = Command::new(&staged)
        .arg("--version")
        .output()
        .map_err(|e| format!("downloaded update could not be run for verification ({e})"))?;
    if !probe.status.success() {
        let _ = std::fs::remove_file(&staged);
        return Err("downloaded update failed its version check".to_string());
    }
    let version_out = String::from_utf8_lossy(&probe.stdout).trim().to_string();
    let expected = format!("GoofyCam {expected_version}");
    if version_out != expected {
        let _ = std::fs::remove_file(&staged);
        return Err(format!(
            "downloaded update reported '{version_out}', expected '{expected}'"
        ));
    }
    Ok(staged)
}

fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Launch the detached replacement helper and return once it has started.
/// The caller should save state and exit immediately afterwards.
pub(crate) fn install_staged_update(staged: &Path) -> Result<(), String> {
    let exe = current_exe_path()?;
    let exe_s = exe.to_string_lossy().into_owned();
    let staged_s = staged.to_string_lossy().into_owned();
    let backup_s = format!("{exe_s}.bak");
    let log_path = exe
        .parent()
        .and_then(|p| p.join(".goofycam-update").join("update.log").to_str().map(str::to_owned))
        .unwrap_or_else(|| "GoofyCam-update.log".to_string());

    // Wait for the old process (by PID) to release the file. Move is atomic
    // on the same volume. Verify before relaunch; restore backup on failure.
    let script = format!(
        "$ErrorActionPreference='Stop'; \
         $pidToWait={}; \
         $exe={}; $staged={}; $backup={}; $log={}; \
         function Log([string]$m) {{ try {{ Add-Content -LiteralPath $log -Value ((Get-Date -Format o) + ' ' + $m) }} catch {{}} }}; \
         try {{ \
           Log 'helper started'; \
           Wait-Process -Id $pidToWait -Timeout 30 -ErrorAction SilentlyContinue; \
           Start-Sleep -Milliseconds 500; \
           if (Test-Path -LiteralPath $backup) {{ Remove-Item -LiteralPath $backup -Force }}; \
           Move-Item -LiteralPath $exe -Destination $backup -Force; \
           try {{ \
             Move-Item -LiteralPath $staged -Destination $exe -Force; \
           }} catch {{ \
             Log ('move failed: ' + $_.Exception.Message); \
             Move-Item -LiteralPath $backup -Destination $exe -Force; \
             throw; \
           }}; \
           Log 'replacement complete; launching updated GoofyCam'; \
           Start-Process -FilePath $exe; \
           Start-Sleep -Seconds 2; \
           Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue; \
           Log 'update finished'; \
         }} catch {{ \
           Log ('update failed: ' + $_.Exception.Message); \
           try {{ \
             if ((Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $exe)) {{ Move-Item -LiteralPath $backup -Destination $exe -Force }}; \
             if (Test-Path -LiteralPath $exe) {{ Start-Process -FilePath $exe }}; \
           }} catch {{ Log ('rollback/relaunch failed: ' + $_.Exception.Message) }}; \
         }}",
        std::process::id(),
        ps_single_quote(&exe_s),
        ps_single_quote(&staged_s),
        ps_single_quote(&backup_s),
        ps_single_quote(&log_path),
    );

    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .status()
        .map_err(|e| format!("could not start the update helper ({e})"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("update helper failed to start ({status})"))
    }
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
        assert!(!is_newer("v1.2", "0.1.0"));
        assert!(!is_newer("1.2.", "0.1.0"));
        assert!(!is_newer("", "0.1.0"));
        assert!(is_newer("V1.2.3", "1.2.2"));
        assert!(!is_newer("vv1.2.3", "0.1.0"));
        assert!(is_newer("  v1.0.0  ", "0.9.9"));
        assert!(is_newer("1.0.0+build5", "0.9.9"));
        assert!(is_newer("1.0.0.4", "0.9.9"));
        assert!(!is_newer("1.0.0-rc.1", "1.0.0"));
        assert!(is_newer("1.0.1-rc.1", "1.0.0"));
        assert!(!is_newer("99999999999.0.0", "0.1.0"));
        assert!(!is_newer("v1.2.x", "0.1.0"));
        assert!(!is_newer("v9.9.9", "dev"));
    }

    #[test]
    fn newer_tag_without_url_is_not_up_to_date() {
        assert!(matches!(
            classify_release(Some("v9.9.9"), None, None, "0.1.0"),
            UpdateOutcome::Failed(_)
        ));
        assert!(matches!(
            classify_release(Some("v9.9.9"), Some("https://example.test/r"), None, "0.1.0"),
            UpdateOutcome::Available { .. }
        ));
        assert!(matches!(
            classify_release(Some("v0.1.0"), None, None, "0.1.0"),
            UpdateOutcome::UpToDate
        ));
        assert!(matches!(
            classify_release(None, None, None, "0.1.0"),
            UpdateOutcome::Failed(_)
        ));
        match classify_release(Some("V1.2.3"), Some("u"), None, "0.1.0") {
            UpdateOutcome::Available { version, .. } => assert_eq!(version, "1.2.3"),
            _ => panic!("expected Available"),
        }
    }

    #[test]
    fn field_parse_unicode_escapes() {
        let j = r#"{"tag_name":"v1.2.3","html_url":"https://example.test/caf\u00e9/\ud83c\udfa5"}"#;
        assert_eq!(
            json_string_field(j, "html_url").as_deref(),
            Some("https://example.test/café/🎥")
        );
        assert_eq!(json_string_field(r#"{"k":"\ud83cX"}"#, "k"), None);
        assert_eq!(json_string_field(r#"{"k":"\ud83c"}"#, "k"), None);
        assert_eq!(json_string_field(r#"{"k":"\u00zz"}"#, "k"), None);
        assert_eq!(json_string_field(r#"{"k":"\udfa5"}"#, "k"), None);
    }

    #[test]
    fn parses_direct_exe_asset_only() {
        let j = r#"{
          "tag_name":"v0.1.2",
          "html_url":"https://example.test/release",
          "assets":[
            {"name":"GoofyCam-v0.1.2-win-x64.zip","size":111,"browser_download_url":"https://example.test/zip","digest":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
            {"name":"GoofyCam.exe","size":679936,"browser_download_url":"https://example.test/GoofyCam.exe","digest":"sha256:26F63E4CFB1A0B36E46A45136828E777017616B1FE32A8ED23EB973B6FBA1A20"}
          ]
        }"#;
        let asset = parse_release_asset(j).expect("asset");
        assert_eq!(asset.name, "GoofyCam.exe");
        assert_eq!(asset.size, Some(679936));
        assert_eq!(asset.download_url, "https://example.test/GoofyCam.exe");
        assert_eq!(
            asset.digest_sha256.as_deref(),
            Some("26f63e4cfb1a0b36e46a45136828e777017616b1fe32a8ed23eb973b6fba1a20")
        );
    }

    #[test]
    fn sha256_standard_vectors() {
        assert_eq!(
            sha256::digest_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256::digest_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256::digest_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
}
