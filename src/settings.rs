//! Tiny hand-rolled JSON persistence for per-camera profiles.
//!
//! Format is deliberately simple and versioned so a corrupt file degrades to
//! defaults instead of breaking startup. Writes are atomic (tmp + rename).

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;

use crate::models::{CameraProfile, PresetData, PropertyState, Settings};

pub(crate) fn settings_path() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.is_empty() {
            return PathBuf::from(local).join("GoofyCam").join("settings.json");
        }
    }
    PathBuf::from("settings.json")
}

pub(crate) fn load_settings() -> Settings {
    let path = settings_path();
    let raw = match std::fs::File::open(&path) {
        Ok(mut f) => {
            let mut s = String::new();
            if f.read_to_string(&mut s).is_err() {
                return Settings::default();
            }
            s
        }
        Err(_) => return Settings::default(),
    };
    parse_settings(&raw).unwrap_or_default()
}

pub(crate) fn save_settings(settings: &Settings) {
    let json = to_json(settings);
    let path = settings_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Unique-ish tmp name in the same directory: fixed names collide when
    // two instances save concurrently, and a stale tmp from a crashed save
    // would otherwise be silently reused.
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, json).is_ok() {
        // `rename` cannot replace an existing destination on some platforms
        // (notably Windows with some AV interference), so remove the old
        // file first. Best effort only: a failed remove/rename just leaves
        // the previous settings in place.
        let _ = std::fs::remove_file(&path);
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn props_json(props: &std::collections::HashMap<String, PropertyState>) -> String {
    let mut pkeys: Vec<&String> = props.keys().collect();
    pkeys.sort();
    let mut out = String::from("{");
    let mut first = true;
    for pk in pkeys {
        let st = &props[pk];
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push_str(&format!(
            "\"{}\": {{\"value\": {}, \"auto\": {}}}",
            escape(pk),
            st.value,
            if st.auto { "true" } else { "false" }
        ));
    }
    out.push('}');
    out
}

fn to_json(settings: &Settings) -> String {
    let mut keys: Vec<&String> = settings.cameras.keys().collect();
    keys.sort();
    let mut s = String::from("{\n  \"version\": 1,\n  \"lastCameraKey\": \"");
    s.push_str(&escape(&settings.last_camera_key));
    s.push_str("\",\n  \"cameras\": {\n");
    let mut first_cam = true;
    for key in keys {
        let cam = &settings.cameras[key];
        if !first_cam {
            s.push_str(",\n");
        }
        first_cam = false;
        s.push_str(&format!("    \"{}\": {{\n", escape(key)));
        s.push_str(&format!("      \"formatLabel\": \"{}\",\n", escape(&cam.format_label)));
        s.push_str(&format!("      \"digitalZoomPercent\": {},\n", cam.digital_zoom_percent));
        s.push_str(&format!("      \"effect\": {},\n", cam.effect));
        s.push_str(&format!("      \"properties\": {},\n", props_json(&cam.properties)));
        // Named presets.
        let mut names: Vec<&String> = cam.presets.keys().collect();
        names.sort();
        s.push_str("      \"presets\": {\n");
        let mut first_preset = true;
        for name in names {
            let pr = &cam.presets[name];
            if !first_preset {
                s.push_str(",\n");
            }
            first_preset = false;
            s.push_str(&format!("        \"{}\": {{\n", escape(name)));
            s.push_str(&format!("          \"formatLabel\": \"{}\",\n", escape(&pr.format_label)));
            s.push_str(&format!("          \"digitalZoomPercent\": {},\n", pr.digital_zoom_percent));
            s.push_str(&format!("          \"effect\": {},\n", pr.effect));
            s.push_str(&format!("          \"properties\": {}\n", props_json(&pr.properties)));
            s.push_str("        }");
        }
        s.push_str("\n      }\n    }");
    }
    s.push_str("\n  }\n}\n");
    s
}

// ---------------------------------------------------------------------------
// Minimal JSON readers (only the shapes we write).

// All lookups are scoped to the *top level* of the object they are given:
// nested objects (e.g. a profile's "presets") are skipped as opaque values,
// so a key inside a preset can never be mistaken for the profile's own key
// regardless of field order, and bytes inside strings (device keys contain
// `{GUID}` and backslashes) are never treated as structure.

const MAX_DEPTH: usize = 128;

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
        i += 1;
    }
    i
}

fn parse_hex4(s: &str, i: usize) -> Option<u16> {
    let bytes = s.as_bytes();
    let mut v: u16 = 0;
    for k in 0..4 {
        let d = (*bytes.get(i + k)? as char).to_digit(16)? as u16;
        v = (v << 4) | d;
    }
    Some(v)
}

/// Parse a JSON string starting at the `"` at `start`.
/// Returns the decoded string and the index just past the closing quote.
/// Handles every JSON escape, including `\uXXXX` and surrogate pairs
/// (which `escape()` relies on for control characters). Invalid escapes,
/// unpaired surrogates and raw control characters are rejected.
fn parse_string_at(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                let e = *bytes.get(i + 1)?;
                match e {
                    b'"' => { out.push('"'); i += 2; }
                    b'\\' => { out.push('\\'); i += 2; }
                    b'/' => { out.push('/'); i += 2; }
                    b'b' => { out.push('\u{8}'); i += 2; }
                    b'f' => { out.push('\u{c}'); i += 2; }
                    b'n' => { out.push('\n'); i += 2; }
                    b'r' => { out.push('\r'); i += 2; }
                    b't' => { out.push('\t'); i += 2; }
                    b'u' => {
                        let cp = parse_hex4(s, i + 2)? as u32;
                        if (0xD800..0xDC00).contains(&cp) {
                            // High surrogate: must be followed by `\uXXXX` low.
                            if bytes.get(i + 6) != Some(&b'\\') || bytes.get(i + 7) != Some(&b'u') {
                                return None;
                            }
                            let lo = parse_hex4(s, i + 8)? as u32;
                            if !(0xDC00..0xE000).contains(&lo) {
                                return None;
                            }
                            let c = 0x10000 + (((cp - 0xD800) << 10) + (lo - 0xDC00));
                            out.push(char::from_u32(c)?);
                            i += 12;
                        } else if (0xDC00..0xE000).contains(&cp) {
                            return None; // lone low surrogate
                        } else {
                            out.push(char::from_u32(cp)?);
                            i += 6;
                        }
                    }
                    _ => return None,
                }
            }
            0x00..=0x1F => return None,
            b => {
                let ch_len = utf8_len(b);
                if i + ch_len > bytes.len() {
                    return None;
                }
                out.push_str(&s[i..i + ch_len]);
                i += ch_len;
            }
        }
    }
    None
}

fn skip_number(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    if bytes.get(i) == Some(&b'-') {
        i += 1;
    }
    match bytes.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            while matches!(bytes.get(i), Some(b'0'..=b'9')) {
                i += 1;
            }
        }
        _ => return None,
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if !matches!(bytes.get(i), Some(b'0'..=b'9')) {
            return None;
        }
        while matches!(bytes.get(i), Some(b'0'..=b'9')) {
            i += 1;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !matches!(bytes.get(i), Some(b'0'..=b'9')) {
            return None;
        }
        while matches!(bytes.get(i), Some(b'0'..=b'9')) {
            i += 1;
        }
    }
    Some(i)
}

/// Skip one JSON value starting at or after `start` (leading whitespace is
/// skipped). Returns the index just past the value. Strict: object keys must
/// be strings, no trailing commas, strings must be well-formed.
fn skip_value(s: &str, start: usize) -> Option<usize> {
    skip_value_depth(s, start, 0)
}

fn skip_value_depth(s: &str, start: usize, depth: usize) -> Option<usize> {
    if depth > MAX_DEPTH {
        return None;
    }
    let bytes = s.as_bytes();
    let i = skip_ws(bytes, start);
    match bytes.get(i)? {
        b'"' => parse_string_at(s, i).map(|(_, next)| next),
        b'{' => skip_composite(s, i, b'{', b'}', depth),
        b'[' => skip_composite(s, i, b'[', b']', depth),
        b't' => expect_literal(s, i, b"true"),
        b'f' => expect_literal(s, i, b"false"),
        b'n' => expect_literal(s, i, b"null"),
        b'-' | b'0'..=b'9' => skip_number(s, i),
        _ => None,
    }
}

fn expect_literal(s: &str, start: usize, lit: &[u8]) -> Option<usize> {
    if s.as_bytes().get(start..start + lit.len()) == Some(lit) {
        Some(start + lit.len())
    } else {
        None
    }
}

fn skip_composite(s: &str, start: usize, open: u8, close: u8, depth: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = skip_ws(bytes, start + 1);
    if bytes.get(i) == Some(&close) {
        return Some(i + 1);
    }
    loop {
        if open == b'{' {
            i = skip_ws(bytes, i);
            let (_, next) = parse_string_at(s, i)?;
            i = skip_ws(bytes, next);
            if bytes.get(i) != Some(&b':') {
                return None;
            }
            i += 1;
        }
        i = skip_value_depth(s, i, depth + 1)?;
        i = skip_ws(bytes, i);
        match bytes.get(i) {
            Some(b',') => i += 1,
            Some(&c) if c == close => return Some(i + 1),
            _ => return None,
        }
    }
}

/// Top-level members of the object slice `obj` (which must be a `{...}`), as
/// `(decoded key, value_start, value_end)` with indices into `obj`.
/// Returns the members collected before any malformation.
fn object_entries(obj: &str) -> Vec<(String, usize, usize)> {
    let bytes = obj.as_bytes();
    let mut out = Vec::new();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return out;
    }
    i = skip_ws(bytes, i + 1);
    if bytes.get(i) == Some(&b'}') {
        return out;
    }
    loop {
        i = skip_ws(bytes, i);
        let Some((key, next)) = parse_string_at(obj, i) else {
            return out;
        };
        i = skip_ws(bytes, next);
        if bytes.get(i) != Some(&b':') {
            return out;
        }
        let vstart = skip_ws(bytes, i + 1);
        let Some(vend) = skip_value(obj, vstart) else {
            return out;
        };
        out.push((key, vstart, vend));
        i = skip_ws(bytes, vend);
        match bytes.get(i) {
            Some(b',') => i += 1,
            _ => return out,
        }
    }
}

/// Byte index of the value of top-level key `key` in object slice `obj`.
fn find_key_value(obj: &str, key: &str) -> Option<usize> {
    object_entries(obj)
        .into_iter()
        .find(|(k, _, _)| k == key)
        .map(|(_, vs, _)| vs)
}

/// The slice of the object that is the value of top-level key `key`.
fn top_level_object_value<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    let vs = find_key_value(obj, key)?;
    if obj.as_bytes().get(vs) != Some(&b'{') {
        return None;
    }
    let ve = skip_value(obj, vs)?;
    Some(&obj[vs..ve])
}

/// String value of top-level key `key` in object slice `obj`.
fn get_string(obj: &str, key: &str) -> Option<String> {
    let vs = find_key_value(obj, key)?;
    parse_string_at(obj, vs).map(|(s, _)| s)
}

/// Integer value of top-level key `key` in object slice `obj` (default if
/// absent or not a plain JSON integer).
fn get_i32(obj: &str, key: &str, default: i32) -> i32 {
    let Some(vs) = find_key_value(obj, key) else {
        return default;
    };
    let Some(ve) = skip_number(obj, vs) else {
        return default;
    };
    let tok = &obj[vs..ve];
    if tok.contains('.') || tok.contains('e') || tok.contains('E') {
        return default;
    }
    tok.parse::<i32>().unwrap_or(default)
}

/// Parse and strictly validate `raw` as one JSON document. Returns a
/// `Settings` only if the whole document is a single object whose
/// `"cameras"` value is an object; anything else (truncated, trailing
/// garbage, wrong root type, ...) yields `None` so `load_settings` can
/// fall back to defaults.
fn parse_settings(raw: &str) -> Option<Settings> {
    let bytes = raw.as_bytes();
    let start = skip_ws(bytes, 0);
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let root_end = skip_value(raw, start)?;
    // The document must be exactly one value: nothing but whitespace after.
    if skip_ws(bytes, root_end) != bytes.len() {
        return None;
    }
    let root = &raw[start..root_end];

    // "cameras" must be present and an object — otherwise this is not a
    // settings file we can trust (e.g. `{}`), and load falls back to defaults.
    let cameras_obj = top_level_object_value(root, "cameras")?;

    let mut settings = Settings::default();
    settings.last_camera_key = get_string(root, "lastCameraKey").unwrap_or_default();
    for (key, vs, ve) in object_entries(cameras_obj) {
        if cameras_obj.as_bytes().get(vs) != Some(&b'{') {
            continue;
        }
        let profile = parse_profile(&cameras_obj[vs..ve]);
        settings.cameras.insert(key, profile);
    }
    Some(settings)
}

/// Parse the `"properties"` object attached to `obj` (top-level key only, so
/// a preset's properties are never picked up as the profile's own).
fn parse_properties_into(
    obj: &str,
    out: &mut std::collections::HashMap<String, PropertyState>,
) {
    let Some(inner) = top_level_object_value(obj, "properties") else {
        return;
    };
    for (key, vs, ve) in object_entries(inner) {
        if inner.as_bytes().get(vs) != Some(&b'{') {
            continue;
        }
        let pobj = &inner[vs..ve];
        let value = get_i32(pobj, "value", 0);
        let auto = object_entries(pobj)
            .into_iter()
            .find(|(k, _, _)| k == "auto")
            .map(|(_, avs, ave)| &pobj[avs..ave] == "true")
            .unwrap_or(false);
        out.insert(key, PropertyState { value, auto });
    }
}

fn parse_preset(obj: &str) -> PresetData {
    let mut preset = PresetData {
        format_label: get_string(obj, "formatLabel").unwrap_or_default(),
        digital_zoom_percent: get_i32(obj, "digitalZoomPercent", 100),
        effect: get_i32(obj, "effect", 0),
        ..Default::default()
    };
    parse_properties_into(obj, &mut preset.properties);
    preset
}

fn parse_profile(obj: &str) -> CameraProfile {
    let mut profile = CameraProfile {
        format_label: get_string(obj, "formatLabel").unwrap_or_default(),
        digital_zoom_percent: get_i32(obj, "digitalZoomPercent", 100),
        effect: get_i32(obj, "effect", 0),
        ..Default::default()
    };
    parse_properties_into(obj, &mut profile.properties);
    // Named presets (absent in older files — tolerated). Only the
    // profile's top-level "presets" object is read, never a preset's keys.
    if let Some(inner) = top_level_object_value(obj, "presets") {
        for (name, vs, ve) in object_entries(inner) {
            if inner.as_bytes().get(vs) != Some(&b'{') {
                continue;
            }
            let preset = parse_preset(&inner[vs..ve]);
            profile.presets.insert(name, preset);
        }
    }
    profile
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

pub(crate) fn get_profile<'a>(settings: &'a mut Settings, key: &str) -> &'a mut CameraProfile {
    settings
        .cameras
        .entry(key.to_string())
        .or_insert_with(CameraProfile::default)
}

#[allow(dead_code)]
fn _unused(_: &HashMap<String, PropertyState>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{CameraProfile, PresetData, PropertyState, Settings};
    use std::collections::HashMap;

    const DEVICE_KEY_1: &str =
        r"@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\DirectShow Softcam";
    const DEVICE_KEY_2: &str =
        r"@device:pnp:\?\usb#vid_046d&pid_0825&mi_00#{65e8773d-8f56-11d0-a3bc-e45f6b4d1234}\global";

    fn make_preset(
        format_label: &str,
        zoom: i32,
        effect: i32,
        props: &[(&str, i32, bool)],
    ) -> PresetData {
        PresetData {
            properties: props
                .iter()
                .map(|(k, v, a)| {
                    (
                        k.to_string(),
                        PropertyState {
                            value: *v,
                            auto: *a,
                        },
                    )
                })
                .collect(),
            format_label: format_label.to_string(),
            digital_zoom_percent: zoom,
            effect,
        }
    }

    fn make_profile(
        format_label: &str,
        zoom: i32,
        effect: i32,
        props: &[(&str, i32, bool)],
        presets: &[(&str, PresetData)],
    ) -> CameraProfile {
        CameraProfile {
            properties: props
                .iter()
                .map(|(k, v, a)| {
                    (
                        k.to_string(),
                        PropertyState {
                            value: *v,
                            auto: *a,
                        },
                    )
                })
                .collect(),
            format_label: format_label.to_string(),
            digital_zoom_percent: zoom,
            effect,
            presets: presets
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        }
    }

    /// Independent strict-JSON checker (test-only, does not reuse the
    /// production parser) used to prove `to_json` emits valid JSON.
    struct StrictParser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }

    impl<'a> StrictParser<'a> {
        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.pos).copied()
        }
        fn ws(&mut self) {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                self.pos += 1;
            }
        }
        fn eat(&mut self, b: u8) -> bool {
            if self.peek() == Some(b) {
                self.pos += 1;
                true
            } else {
                false
            }
        }
        fn value(&mut self, depth: usize) -> bool {
            if depth > 64 {
                return false;
            }
            self.ws();
            match self.peek() {
                Some(b'{') => self.object(depth),
                Some(b'[') => self.array(depth),
                Some(b'"') => self.string(),
                Some(b't') => self.literal(b"true"),
                Some(b'f') => self.literal(b"false"),
                Some(b'n') => self.literal(b"null"),
                Some(b'-' | b'0'..=b'9') => self.number(),
                _ => false,
            }
        }
        fn literal(&mut self, lit: &[u8]) -> bool {
            if self.bytes[self.pos..].starts_with(lit) {
                self.pos += lit.len();
                true
            } else {
                false
            }
        }
        fn object(&mut self, depth: usize) -> bool {
            if !self.eat(b'{') {
                return false;
            }
            self.ws();
            if self.eat(b'}') {
                return true;
            }
            loop {
                self.ws();
                if !self.string() {
                    return false;
                }
                self.ws();
                if !self.eat(b':') || !self.value(depth + 1) {
                    return false;
                }
                self.ws();
                if self.eat(b',') {
                    continue;
                }
                return self.eat(b'}');
            }
        }
        fn array(&mut self, depth: usize) -> bool {
            if !self.eat(b'[') {
                return false;
            }
            self.ws();
            if self.eat(b']') {
                return true;
            }
            loop {
                if !self.value(depth + 1) {
                    return false;
                }
                self.ws();
                if self.eat(b',') {
                    continue;
                }
                return self.eat(b']');
            }
        }
        fn string(&mut self) -> bool {
            if !self.eat(b'"') {
                return false;
            }
            loop {
                match self.peek() {
                    None => return false,
                    Some(b'"') => {
                        self.pos += 1;
                        return true;
                    }
                    Some(b'\\') => {
                        self.pos += 1;
                        match self.peek() {
                            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                                self.pos += 1;
                            }
                            Some(b'u') => {
                                self.pos += 1;
                                for _ in 0..4 {
                                    match self.peek() {
                                        Some(c) if (c as char).is_ascii_hexdigit() => {
                                            self.pos += 1;
                                        }
                                        _ => return false,
                                    }
                                }
                            }
                            _ => return false,
                        }
                    }
                    Some(c) if c < 0x20 => return false,
                    Some(_) => {
                        self.pos += 1;
                    }
                }
            }
        }
        fn number(&mut self) -> bool {
            if self.peek() == Some(b'-') {
                self.pos += 1;
            }
            match self.peek() {
                Some(b'0') => {
                    self.pos += 1;
                }
                Some(b'1'..=b'9') => {
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                }
                _ => return false,
            }
            if self.peek() == Some(b'.') {
                self.pos += 1;
                if !matches!(self.peek(), Some(b'0'..=b'9')) {
                    return false;
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                self.pos += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                if !matches!(self.peek(), Some(b'0'..=b'9')) {
                    return false;
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            true
        }
    }

    fn strict_json_ok(s: &str) -> bool {
        let mut p = StrictParser {
            bytes: s.as_bytes(),
            pos: 0,
        };
        p.value(0) && {
            p.ws();
            p.pos == p.bytes.len()
        }
    }

    fn assert_roundtrip(settings: &Settings) {
        let json = to_json(settings);
        assert!(
            strict_json_ok(&json),
            "writer output is not strict JSON:\n{json}"
        );
        let parsed = parse_settings(&json).expect("round-trip parse failed");
        assert_eq!(&parsed, settings, "round-trip mismatch for:\n{json}");
    }

    #[test]
    fn roundtrip_single_camera_realistic_device_key() {
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_1.to_string();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            make_profile(
                "1280x720 @ 30 fps",
                150,
                3,
                &[
                    ("Exposure", -7, false),
                    ("Brightness", 128, true),
                    ("Pan", -264, false),
                    ("Zoom", 250, true),
                ],
                &[(
                    "Daylight",
                    make_preset("1920x1080 @ 30 fps", 100, 0, &[("Exposure", -3, false)]),
                )],
            ),
        );
        assert_roundtrip(&settings);
        let parsed = parse_settings(&to_json(&settings)).unwrap();
        let cam = &parsed.cameras[DEVICE_KEY_1];
        assert_eq!(cam.format_label, "1280x720 @ 30 fps");
        assert_eq!(cam.digital_zoom_percent, 150);
        assert_eq!(cam.effect, 3);
        assert_eq!(cam.properties["Exposure"].value, -7);
        assert!(cam.properties["Brightness"].auto);
        assert!(!cam.properties["Pan"].auto);
        assert_eq!(cam.presets["Daylight"].properties["Exposure"].value, -3);
    }

    #[test]
    fn roundtrip_two_cameras_preserves_last_camera_key() {
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_2.to_string();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            make_profile(
                "640x480 @ 15 fps",
                100,
                0,
                &[("Gain", -10, true)],
                &[],
            ),
        );
        settings.cameras.insert(
            DEVICE_KEY_2.to_string(),
            make_profile(
                "2560x1440 @ 30 fps",
                200,
                1,
                &[("WhiteBalance", 4500, false), ("Gamma", 42, true)],
                &[(
                    "Night",
                    make_preset("2560x1440 @ 15 fps", 300, 2, &[("Brightness", 99, false)]),
                )],
            ),
        );
        assert_roundtrip(&settings);
        let parsed = parse_settings(&to_json(&settings)).unwrap();
        assert_eq!(parsed.last_camera_key, DEVICE_KEY_2);
        assert_eq!(parsed.cameras.len(), 2);
        assert_eq!(parsed.cameras[DEVICE_KEY_1].effect, 0);
        assert_eq!(parsed.cameras[DEVICE_KEY_2].presets["Night"].digital_zoom_percent, 300);
    }

    #[test]
    fn roundtrip_preset_names_tricky() {
        let names: Vec<&str> = vec![
            "Say \"cheese\"",
            "back\\slash name",
            "trailing backslash\\",
            "  spaced  name  ",
            "café ☕ 日本語 🎥",
            "braces {860BB310-5D01-11D0-BD3B-00A0C911CE86} preset",
            "line\nbreak\ttab",
            "{\"formatLabel\": \"evil\", \"digitalZoomPercent\": 999}",
        ];
        let mut presets: HashMap<String, PresetData> = HashMap::new();
        for (i, name) in names.iter().enumerate() {
            presets.insert(
                (*name).to_string(),
                make_preset(
                    &format!("fmt{i}"),
                    100 + i as i32,
                    (i % 4) as i32,
                    &[("Exposure", -(i as i32), i % 2 == 0)],
                ),
            );
        }
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_1.to_string();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            CameraProfile {
                properties: HashMap::new(),
                format_label: "1280x720 @ 30 fps".to_string(),
                digital_zoom_percent: 100,
                effect: 0,
                presets,
            },
        );
        assert_roundtrip(&settings);
        let parsed = parse_settings(&to_json(&settings)).unwrap();
        let got = &parsed.cameras[DEVICE_KEY_1].presets;
        assert_eq!(got.len(), names.len());
        for (i, name) in names.iter().enumerate() {
            assert_eq!(got[*name].format_label, format!("fmt{i}"));
            assert_eq!(got[*name].properties["Exposure"].value, -(i as i32));
        }
    }

    #[test]
    fn roundtrip_values_containing_key_like_text() {
        // Escaped quotes inside string values must not be mistaken for
        // real object keys by the parser.
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_1.to_string();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            make_profile(
                "1920x1080 \"digitalZoomPercent\": 999, \"effect\": 99",
                150,
                2,
                &[("Pan", 10, false)],
                &[(
                    "tricky",
                    make_preset(
                        "\"formatLabel\": \"evil\" \"properties\": {}",
                        175,
                        1,
                        &[("Tilt", -3, true)],
                    ),
                )],
            ),
        );
        assert_roundtrip(&settings);
        let parsed = parse_settings(&to_json(&settings)).unwrap();
        let cam = &parsed.cameras[DEVICE_KEY_1];
        assert_eq!(cam.digital_zoom_percent, 150);
        assert_eq!(cam.effect, 2);
        assert_eq!(cam.presets["tricky"].digital_zoom_percent, 175);
    }

    #[test]
    fn roundtrip_control_characters() {
        // escape() emits \u00XX for most control chars; the parser must
        // turn those back into the original characters.
        let preset_name = "bell\u{7} backspace\u{8} formfeed\u{c} soh\u{1} esc\u{1b}";
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_1.to_string();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            make_profile(
                "fmt\u{1}\u{1f} label",
                100,
                0,
                &[],
                &[("p", make_preset("x", 100, 0, &[]))],
            ),
        );
        settings
            .cameras
            .get_mut(DEVICE_KEY_1)
            .unwrap()
            .presets
            .insert(
            preset_name.to_string(),
            make_preset("y", 120, 1, &[("Zoom", 5, true)]),
        );
        let json = to_json(&settings);
        assert!(json.contains("\\u0001"), "expected \\u0001 escape in:\n{json}");
        assert_roundtrip(&settings);
    }

    #[test]
    fn roundtrip_empty_settings_and_camera() {
        assert_roundtrip(&Settings::default());
        let mut settings = Settings::default();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            make_profile("", 100, 0, &[], &[]),
        );
        assert_roundtrip(&settings);
    }

    #[test]
    fn roundtrip_boundary_property_values() {
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_1.to_string();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            make_profile(
                "1280x720 @ 30 fps",
                0,
                3,
                &[
                    ("Min", i32::MIN, false),
                    ("Max", i32::MAX, true),
                    ("Neg", -1, false),
                    ("Zero", 0, false),
                ],
                &[],
            ),
        );
        assert_roundtrip(&settings);
    }

    #[test]
    fn legacy_file_without_presets_loads() {
        let raw = r##"{
  "version": 1,
  "lastCameraKey": "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\DirectShow Softcam",
  "cameras": {
    "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\DirectShow Softcam": {
      "formatLabel": "640x480 @ 15 fps",
      "digitalZoomPercent": 125,
      "effect": 3,
      "properties": {"Exposure": {"value": -5, "auto": false}, "Brightness": {"value": 200, "auto": true}}
    }
  }
}
"##;
        let parsed = parse_settings(raw).expect("legacy file must load");
        assert_eq!(parsed.last_camera_key, DEVICE_KEY_1);
        let cam = &parsed.cameras[DEVICE_KEY_1];
        assert_eq!(cam.format_label, "640x480 @ 15 fps");
        assert_eq!(cam.digital_zoom_percent, 125);
        assert_eq!(cam.effect, 3);
        assert_eq!(cam.properties["Exposure"].value, -5);
        assert!(!cam.properties["Exposure"].auto);
        assert!(cam.properties["Brightness"].auto);
        assert!(cam.presets.is_empty(), "legacy profile must have no presets");
    }

    #[test]
    fn legacy_reordered_fields_and_whitespace() {
        // Hand-edited / foreign-ordered JSON: presets before the profile's
        // own fields, spaces around colons. Field lookup must be scoped
        // to the right object, not "first match in the blob".
        let raw = r##"{"version": 1, "lastCameraKey": "cam1", "cameras": {"cam1": {
  "presets": {"Evening": {"formatLabel": "preset-format", "digitalZoomPercent": 55, "effect": 2, "properties": {"Pan": {"value": 77, "auto": true}}}},
  "properties": {"Exposure": {"value" : -42, "auto" : true}, "Brightness": {"value": 9, "auto": false}},
  "effect": 1,
  "formatLabel": "real-format",
  "digitalZoomPercent": 175
}}}"##;
        let parsed = parse_settings(raw).expect("reordered legacy JSON must load");
        let cam = &parsed.cameras["cam1"];
        assert_eq!(cam.format_label, "real-format");
        assert_eq!(cam.digital_zoom_percent, 175);
        assert_eq!(cam.effect, 1);
        assert_eq!(cam.properties["Exposure"].value, -42);
        assert!(cam.properties["Exposure"].auto);
        assert_eq!(cam.properties["Brightness"].value, 9);
        assert!(!cam.properties.contains_key("Pan"));
        let preset = &cam.presets["Evening"];
        assert_eq!(preset.format_label, "preset-format");
        assert_eq!(preset.digital_zoom_percent, 55);
        assert_eq!(preset.properties["Pan"].value, 77);
        assert!(preset.properties["Pan"].auto);
    }

    #[test]
    fn missing_profile_fields_do_not_borrow_from_presets() {
        // A profile object that only carries "presets" (partial/legacy
        // file) must fall back to defaults, not to the preset's values.
        let raw = r##"{"version": 1, "lastCameraKey": "cam1", "cameras": {"cam1": {
  "presets": {"Only": {"formatLabel": "presetfmt", "digitalZoomPercent": 55, "effect": 2, "properties": {"Pan": {"value": 77, "auto": true}}}}
}}}"##;
        let parsed = parse_settings(raw).expect("partial profile must load");
        let cam = &parsed.cameras["cam1"];
        assert_eq!(cam.format_label, "");
        assert_eq!(cam.digital_zoom_percent, 100);
        assert_eq!(cam.effect, 0);
        assert!(cam.properties.is_empty());
        assert_eq!(cam.presets["Only"].format_label, "presetfmt");
        assert_eq!(cam.presets["Only"].properties["Pan"].value, 77);
    }

    #[test]
    fn parser_decodes_unicode_escapes_in_existing_files() {
        let raw = r##"{"version": 1, "lastCameraKey": "cam1", "cameras": {"cam1": {
  "formatLabel": "caf\u00e9 \ud83c\udfa5",
  "digitalZoomPercent": 100,
  "effect": 0,
  "properties": {},
  "presets": {"caf\u00e9 preset": {"formatLabel": "f", "digitalZoomPercent": 100, "effect": 0, "properties": {}}}
}}}"##;
        let parsed = parse_settings(raw).expect("unicode-escaped JSON must load");
        let cam = &parsed.cameras["cam1"];
        assert_eq!(cam.format_label, "café 🎥");
        assert!(cam.presets.contains_key("café preset"));
    }

    #[test]
    fn corrupt_inputs_return_none() {
        let bad_inputs = [
            "",
            "not json",
            "{\"version\":1,\"lastCameraKey\":\"x\",\"cameras\":{\"k\":{\"formatLabel\":\"a\"",
            "{\"cameras\":{}} trailing garbage",
            "{\"cameras\":{},}",
            "[1,2,3]",
            "{}",
            "{\"cameras\":[]}",
            "{\"cameras\":{\"k\":{\"formatLabel\":\"unterminated}}}",
        ];
        for bad in bad_inputs {
            assert!(parse_settings(bad).is_none(), "expected None for: {bad}");
            // load_settings degrades via unwrap_or_default:
            assert_eq!(parse_settings(bad).unwrap_or_default(), Settings::default());
        }
    }

    #[test]
    fn writer_output_is_strict_json() {
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_2.to_string();
        settings.cameras.insert(
            DEVICE_KEY_2.to_string(),
            make_profile(
                "weird \" \\ {}\u{1} fmt",
                133,
                2,
                &[("Exposure", -12, true)],
                &[(
                    "na \"me\" \\",
                    make_preset("f", 100, 0, &[("Pan", 1, false)]),
                )],
            ),
        );
        let json = to_json(&settings);
        assert!(strict_json_ok(&json), "not strict JSON:\n{json}");
        assert!(parse_settings(&json).is_some());
    }

    #[test]
    fn parser_rejects_bad_surrogates_and_escapes() {
        // Unpaired surrogates / bad hex in an existing file must degrade to
        // defaults (None), never panic or yield replacement characters.
        let bad = [
            r#"{"cameras":{"k":{"formatLabel":"\ud83c"}}}"#, // lone high surrogate
            r#"{"cameras":{"k":{"formatLabel":"\ud83cX"}}}"#, // high + junk
            r#"{"cameras":{"k":{"formatLabel":"\udfa5"}}}"#, // lone low surrogate
            r#"{"cameras":{"k":{"formatLabel":"\ud83c\u0041"}}}"#, // high + non-low
            r#"{"cameras":{"k":{"formatLabel":"\u00zz"}}}"#, // bad hex
            r#"{"cameras":{"k":{"formatLabel":"\q"}}}"#, // unknown escape
        ];
        for raw in bad {
            assert!(parse_settings(raw).is_none(), "expected None for: {raw}");
        }
    }

    #[test]
    fn parser_never_panics_on_truncations() {
        // Every char-boundary prefix of a valid file must either parse
        // (only the complete document) or return None — never panic,
        // including prefixes cut inside escapes / `\uXXXX` sequences.
        let mut settings = Settings::default();
        settings.last_camera_key = DEVICE_KEY_1.to_string();
        settings.cameras.insert(
            DEVICE_KEY_1.to_string(),
            make_profile(
                "café 🎥 \"fmt\" \\",
                150,
                2,
                &[("Exposure", -7, true)],
                &[("night", make_preset("f", 100, 0, &[]))],
            ),
        );
        let json = to_json(&settings);
        for i in 0..json.len() {
            if !json.is_char_boundary(i) {
                continue;
            }
            let _ = parse_settings(&json[..i]); // must not panic
        }
        assert!(parse_settings(&json).is_some());
    }

    #[test]
    fn parser_rejects_excessive_nesting() {
        // Depth-capped: a hostile/hand-edited file returns None instead of
        // overflowing the stack.
        let mut raw = String::from("{\"cameras\":{\"k\":");
        for _ in 0..500 {
            raw.push('[');
        }
        for _ in 0..500 {
            raw.push(']');
        }
        raw.push_str("}}");
        assert!(parse_settings(&raw).is_none());
    }
}
