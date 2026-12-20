//! Build-time validation of `waylode-dist-manifest.json` against the vendored
//! `devmap-store` and `dc-store` schema constants.
//!
//! Kept dependency-free (`std` only) so `src-tauri/build.rs` does not pull
//! `serde_json` into `[build-dependencies]`. Every build — including headless
//! `--no-default-features` builds — fails closed if the committed lockfile
//! disagrees with the vendored store readers or carries malformed URLs/digests.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        self.skip_ws();
        match self.next() {
            Some(b) if b == expected => Ok(()),
            Some(b) => Err(format!(
                "expected '{}' at byte {}, got '{}'",
                expected as char, self.pos, b as char
            )),
            None => Err(format!("expected '{}' at EOF", expected as char)),
        }
    }

    fn parse_value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(Json::Str),
            Some(b't') => self.parse_lit(b"true", Json::Bool(true)),
            Some(b'f') => self.parse_lit(b"false", Json::Bool(false)),
            Some(b'n') => self.parse_lit(b"null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_int(),
            Some(b) => Err(format!(
                "unexpected byte '{}' at offset {}",
                b as char, self.pos
            )),
            None => Err("unexpected EOF while parsing JSON".into()),
        }
    }

    fn parse_lit(&mut self, lit: &[u8], val: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn parse_int(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(format!("invalid integer at byte {start}"));
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|e| format!("invalid utf-8 in integer: {e}"))?;
        let num = slice
            .parse::<i64>()
            .map_err(|e| format!("invalid integer {slice:?}: {e}"))?;
        Ok(Json::Int(num))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.next() {
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.next().ok_or("unterminated escape in JSON string")?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        _ => {
                            return Err(format!(
                                "unsupported escape \\{} in JSON string",
                                esc as char
                            ))
                        }
                    }
                }
                b if b < 0x20 => {
                    return Err(format!("unescaped control byte 0x{b:02x} in JSON string"));
                }
                _ => {
                    // Advance through valid UTF-8 sequence starting at self.pos - 1.
                    let start = self.pos - 1;
                    let rest = std::str::from_utf8(&self.bytes[start..])
                        .map_err(|e| format!("invalid UTF-8 in JSON string: {e}"))?;
                    let ch = rest.chars().next().ok_or("unexpected EOF in string")?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_array(&mut self) -> Result<Json, String> {
        self.expect_byte(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b']') => return Ok(Json::Array(items)),
                other => {
                    return Err(format!(
                        "expected ',' or ']' in array at byte {}, got {other:?}",
                        self.pos
                    ));
                }
            }
        }
    }

    fn parse_object(&mut self) -> Result<Json, String> {
        self.expect_byte(b'{')?;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            let val = self.parse_value()?;
            if map.insert(key.clone(), val).is_some() {
                return Err(format!("duplicate JSON key {key:?}"));
            }
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b'}') => return Ok(Json::Object(map)),
                other => {
                    return Err(format!(
                        "expected ',' or '}}' in object at byte {}, got {other:?}",
                        self.pos
                    ));
                }
            }
        }
    }
}

fn parse_json(input: &str) -> Result<Json, String> {
    let mut parser = Parser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing bytes at offset {}", parser.pos));
    }
    Ok(value)
}

fn extract_rust_int_const(source: &str, name: &str, file: &str) -> i64 {
    let needle = format!("pub const {name}:");
    let line = source
        .lines()
        .find(|l| l.trim_start().starts_with(&needle))
        .unwrap_or_else(|| panic!("{file} is missing `{needle}`"));
    let rhs = line
        .split_once('=')
        .unwrap_or_else(|| panic!("{file}: malformed constant `{name}`"))
        .1
        .trim()
        .trim_end_matches(';')
        .trim();
    rhs.parse::<i64>()
        .unwrap_or_else(|e| panic!("{file}: cannot parse `{name}` value {rhs:?}: {e}"))
}

fn require_obj<'a>(val: &'a Json, label: &str) -> &'a BTreeMap<String, Json> {
    match val {
        Json::Object(m) => m,
        _ => panic!("waylode-dist-manifest.json: {label} must be an object"),
    }
}

fn require_str<'a>(obj: &'a BTreeMap<String, Json>, key: &str, label: &str) -> &'a str {
    match obj.get(key) {
        Some(Json::Str(s)) => s.as_str(),
        _ => panic!("waylode-dist-manifest.json: {label}.{key} must be a string"),
    }
}

fn require_int(obj: &BTreeMap<String, Json>, key: &str, label: &str) -> i64 {
    match obj.get(key) {
        Some(Json::Int(v)) => *v,
        _ => panic!("waylode-dist-manifest.json: {label}.{key} must be an integer"),
    }
}

fn opt_int(obj: &BTreeMap<String, Json>, key: &str, label: &str) -> Option<i64> {
    match obj.get(key) {
        None | Some(Json::Null) => None,
        Some(Json::Int(v)) => Some(*v),
        _ => panic!("waylode-dist-manifest.json: {label}.{key} must be an integer or null"),
    }
}

fn is_valid_semver_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let mut parts = rest.split('.');
    let Some(a) = parts.next() else { return false };
    let Some(b) = parts.next() else { return false };
    let Some(c) = parts.next() else { return false };
    if parts.next().is_some() {
        return false;
    }
    [a, b, c]
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

pub fn validate_embedded_dist_manifest() {
    let manifest_path = Path::new("../waylode-dist-manifest.json");
    let devmap_schema_path = Path::new("vendored/devmap-store/src/schema.rs");
    let dc_store_lib_path = Path::new("vendored/dc-store/src/lib.rs");
    let workbench_mod_path = Path::new("vendored/dc-store/src/workbench/mod.rs");

    for path in [
        manifest_path,
        devmap_schema_path,
        dc_store_lib_path,
        workbench_mod_path,
    ] {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let devmap_schema_src = fs::read_to_string(devmap_schema_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", devmap_schema_path.display()));
    let dc_store_lib_src = fs::read_to_string(dc_store_lib_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dc_store_lib_path.display()));
    let workbench_mod_src = fs::read_to_string(workbench_mod_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", workbench_mod_path.display()));

    let min_devmap = extract_rust_int_const(
        &devmap_schema_src,
        "MIN_READER_SCHEMA_VERSION",
        "vendored/devmap-store/src/schema.rs",
    );
    let cur_devmap = extract_rust_int_const(
        &devmap_schema_src,
        "CURRENT_SCHEMA_VERSION",
        "vendored/devmap-store/src/schema.rs",
    );
    let dc_store_schema = extract_rust_int_const(
        &dc_store_lib_src,
        "SCHEMA_VERSION",
        "vendored/dc-store/src/lib.rs",
    );
    let workbench_schema = extract_rust_int_const(
        &workbench_mod_src,
        "WORKBENCH_SCHEMA",
        "vendored/dc-store/src/workbench/mod.rs",
    );

    let raw = fs::read_to_string(manifest_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", manifest_path.display()));
    let root_val = parse_json(&raw)
        .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", manifest_path.display()));
    let root = require_obj(&root_val, "root");

    let schema_version = require_int(root, "schema_version", "root");
    assert_eq!(
        schema_version, 1,
        "waylode-dist-manifest.json: unsupported schema_version {schema_version} (expected 1)"
    );

    if let Some(expected_val) = root.get("expected_schemas") {
        let expected = require_obj(expected_val, "expected_schemas");
        let exp_devmap = require_int(expected, "devmap_store_schema", "expected_schemas");
        let exp_dc = require_int(expected, "dc_store_schema", "expected_schemas");
        let exp_wb = require_int(expected, "workbench_schema", "expected_schemas");
        assert_eq!(
            exp_devmap, cur_devmap,
            "waylode-dist-manifest.json: expected_schemas.devmap_store_schema ({exp_devmap}) != vendored CURRENT_SCHEMA_VERSION ({cur_devmap})"
        );
        assert_eq!(
            exp_dc, dc_store_schema,
            "waylode-dist-manifest.json: expected_schemas.dc_store_schema ({exp_dc}) != vendored dc_store::SCHEMA_VERSION ({dc_store_schema})"
        );
        assert_eq!(
            exp_wb, workbench_schema,
            "waylode-dist-manifest.json: expected_schemas.workbench_schema ({exp_wb}) != vendored dc_store::workbench::WORKBENCH_SCHEMA ({workbench_schema})"
        );
    }

    let sidecars = require_obj(
        root.get("sidecars")
            .expect("waylode-dist-manifest.json: missing `sidecars` object"),
        "sidecars",
    );

    for (tool, entry_val) in sidecars {
        assert!(
            tool == "devmap" || tool == "manvi",
            "waylode-dist-manifest.json: unsupported sidecar tool {tool:?}"
        );
        let label = format!("sidecars.{tool}");
        let entry = require_obj(entry_val, &label);
        let version = require_str(entry, "version", &label);
        assert!(
            is_valid_semver_tag(version),
            "waylode-dist-manifest.json: {label}.version ({version:?}) must be vMAJOR.MINOR.PATCH"
        );

        let entry_devmap = opt_int(entry, "devmap_store_schema", &label);
        let entry_dc = opt_int(entry, "dc_store_schema", &label);
        let entry_wb = opt_int(entry, "workbench_schema", &label);

        if tool == "devmap" {
            let v = entry_devmap.unwrap_or_else(|| {
                panic!("waylode-dist-manifest.json: {label}.devmap_store_schema is required")
            });
            assert!(
                (min_devmap..=cur_devmap).contains(&v),
                "waylode-dist-manifest.json: {label}.devmap_store_schema ({v}) outside vendored bounds [{min_devmap}..={cur_devmap}]"
            );
        } else if let Some(v) = entry_devmap {
            assert!(
                (min_devmap..=cur_devmap).contains(&v),
                "waylode-dist-manifest.json: {label}.devmap_store_schema ({v}) outside vendored bounds [{min_devmap}..={cur_devmap}]"
            );
        }

        if tool == "manvi" {
            let dc = entry_dc.unwrap_or_else(|| {
                panic!("waylode-dist-manifest.json: {label}.dc_store_schema is required")
            });
            let wb = entry_wb.unwrap_or_else(|| {
                panic!("waylode-dist-manifest.json: {label}.workbench_schema is required")
            });
            assert_eq!(
                dc, dc_store_schema,
                "waylode-dist-manifest.json: {label}.dc_store_schema ({dc}) != vendored {dc_store_schema}"
            );
            assert_eq!(
                wb, workbench_schema,
                "waylode-dist-manifest.json: {label}.workbench_schema ({wb}) != vendored {workbench_schema}"
            );
        } else {
            if let Some(dc) = entry_dc {
                assert_eq!(
                    dc, dc_store_schema,
                    "waylode-dist-manifest.json: {label}.dc_store_schema ({dc}) != vendored {dc_store_schema}"
                );
            }
            if let Some(wb) = entry_wb {
                assert_eq!(
                    wb, workbench_schema,
                    "waylode-dist-manifest.json: {label}.workbench_schema ({wb}) != vendored {workbench_schema}"
                );
            }
        }

        let assets = match entry.get("assets") {
            Some(Json::Array(arr)) => arr,
            _ => panic!("waylode-dist-manifest.json: {label}.assets must be an array"),
        };
        assert!(
            !assets.is_empty(),
            "waylode-dist-manifest.json: {label}.assets must not be empty"
        );
        let mut seen_targets = BTreeSet::new();
        for (idx, asset_val) in assets.iter().enumerate() {
            let alabel = format!("{label}.assets[{idx}]");
            let asset = require_obj(asset_val, &alabel);
            let target = require_str(asset, "target", &alabel);
            let asset_name = require_str(asset, "asset_name", &alabel);
            let asset_url = require_str(asset, "asset_url", &alabel);
            let format = require_str(asset, "format", &alabel);
            let sha256 = require_str(asset, "sha256", &alabel);

            assert!(
                !target.is_empty() && seen_targets.insert(target.to_string()),
                "waylode-dist-manifest.json: duplicate or empty target {target:?} in {label}"
            );
            if tool == "manvi" {
                assert!(
                    !target.contains("windows"),
                    "waylode-dist-manifest.json: Windows manvi prebuilts are unsupported ({alabel})"
                );
            }
            assert!(
                !asset_name.is_empty()
                    && !asset_name.contains('/')
                    && !asset_name.contains('\\')
                    && !asset_name.contains(".."),
                "waylode-dist-manifest.json: invalid asset_name {asset_name:?} in {alabel}"
            );
            assert!(
                asset_url.starts_with("https://")
                    && !asset_url
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                    && !asset_url.contains("/releases/latest")
                    && !asset_url.ends_with(".sha256")
                    && asset_url.ends_with(&format!("/releases/download/{version}/{asset_name}")),
                "waylode-dist-manifest.json: invalid asset_url {asset_url:?} in {alabel}"
            );
            assert!(
                matches!(format, "tar.gz" | "tar.xz" | "zip" | "raw"),
                "waylode-dist-manifest.json: unsupported format {format:?} in {alabel}"
            );
            assert!(
                sha256.len() == 64 && sha256.chars().all(|c| c.is_ascii_hexdigit()),
                "waylode-dist-manifest.json: invalid sha256 {sha256:?} in {alabel}"
            );
        }
    }
}
