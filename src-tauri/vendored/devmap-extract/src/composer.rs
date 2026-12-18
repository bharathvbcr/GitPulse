//! Composer (`composer.json`) PSR-4 and PSR-0 autoload manifests.
//!
//! PHP's `use App\Services\Billing;` names a class whose file location is
//! governed by `composer.json`'s `autoload.psr-4`, `autoload-dev.psr-4`,
//! `autoload.psr-0`, and `autoload-dev.psr-0` tables rather than by a single
//! language-mandated root. This module parses those mappings and anchors every
//! target directory to a repo-relative path; deciding which manifest governs a
//! given importer and probing indexed files belongs to the resolver.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Whether a Composer autoload entry follows PSR-4 or PSR-0 path rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ComposerAutoloadStandard {
    #[default]
    Psr4,
    Psr0,
}

/// One namespace-prefix-to-directory mapping from `composer.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ComposerAutoloadEntry {
    /// Namespace prefix with any leading `\` removed. Non-empty PSR-4 prefixes
    /// end with `\`. Empty string means a fallback root for any namespace.
    pub prefix: String,
    /// Repo-relative target directories in declaration order (`""` is repo root).
    pub paths: Vec<String>,
    /// PSR-4 strips `prefix` before appending the remainder; PSR-0 retains the
    /// full namespace path and converts class-name `_` separators to `/`.
    pub standard: ComposerAutoloadStandard,
}

/// One `composer.json` manifest's PSR-4 and PSR-0 autoload mappings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerManifest {
    /// Repo-relative directory holding this `composer.json`; empty at root.
    pub dir: String,
    /// Parsed PSR-4 and PSR-0 entries in deterministic order.
    pub entries: Vec<ComposerAutoloadEntry>,
}

/// Parse one `composer.json` sitting in repo-relative `dir`.
///
/// Returns `Err` when the JSON is malformed, an autoload section has an invalid
/// shape, or a mapped directory is absolute / escapes the repository. A valid
/// `composer.json` with no `psr-4`/`psr-0` sections (such as `classmap`-only)
/// returns `Ok` with empty `entries`.
pub fn parse_composer_json(dir: &str, source: &str) -> Result<ComposerManifest, String> {
    let root: Value = serde_json::from_str(source)
        .map_err(|err| format!("could not be parsed as JSON: {err}"))?;
    let object = root
        .as_object()
        .ok_or_else(|| "top-level JSON value is not an object".to_string())?;

    let mut entries: Vec<ComposerAutoloadEntry> = Vec::new();
    for section in ["autoload", "autoload-dev"] {
        let Some(autoload_val) = object.get(section) else {
            continue;
        };
        if autoload_val.is_null() {
            continue;
        }
        let autoload = autoload_val
            .as_object()
            .ok_or_else(|| format!("`{section}` is not an object"))?;

        for (key, standard) in [
            ("psr-4", ComposerAutoloadStandard::Psr4),
            ("psr-0", ComposerAutoloadStandard::Psr0),
        ] {
            let Some(table_val) = autoload.get(key) else {
                continue;
            };
            if table_val.is_null() {
                continue;
            }
            let table = table_val
                .as_object()
                .ok_or_else(|| format!("`{section}.{key}` is not an object"))?;

            for (raw_prefix, raw_paths) in table {
                let prefix = normalize_prefix(raw_prefix, standard);
                let paths = parse_paths(dir, section, key, raw_prefix, raw_paths)?;
                if paths.is_empty() {
                    continue;
                }
                if let Some(existing) = entries
                    .iter_mut()
                    .find(|e| e.prefix == prefix && e.standard == standard)
                {
                    for path in paths {
                        if !existing.paths.contains(&path) {
                            existing.paths.push(path);
                        }
                    }
                } else {
                    entries.push(ComposerAutoloadEntry {
                        prefix,
                        paths,
                        standard,
                    });
                }
            }
        }
    }

    Ok(ComposerManifest {
        dir: dir.to_string(),
        entries,
    })
}

fn normalize_prefix(raw: &str, standard: ComposerAutoloadStandard) -> String {
    let trimmed = raw.trim().trim_start_matches('\\');
    if trimmed.is_empty() {
        return String::new();
    }
    match standard {
        ComposerAutoloadStandard::Psr4 => {
            if trimmed.ends_with('\\') {
                trimmed.to_string()
            } else {
                format!("{trimmed}\\")
            }
        }
        ComposerAutoloadStandard::Psr0 => trimmed.to_string(),
    }
}

fn parse_paths(
    dir: &str,
    section: &str,
    key: &str,
    prefix: &str,
    value: &Value,
) -> Result<Vec<String>, String> {
    let raw_list: Vec<&str> = match value {
        Value::String(path) => vec![path.as_str()],
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str().ok_or_else(|| {
                    format!("`{section}.{key}[\"{prefix}\"]` holds a non-string path")
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => {
            return Err(format!(
                "`{section}.{key}[\"{prefix}\"]` must be a string or array of strings"
            ));
        }
    };

    let mut out = Vec::new();
    for raw in raw_list {
        let anchored = crate::pyproject::anchor(dir, raw)
            .map_err(|reason| format!("`{section}.{key}[\"{prefix}\"]`: {reason}"))?
            .unwrap_or_default();
        if !out.contains(&anchored) {
            out.push(anchored);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_psr4_autoload_and_autoload_dev_and_multi_dir_arrays() {
        let json = r#"{
            "autoload": {
                "psr-4": {
                    "App\\": ["src/", "legacy/"],
                    "App\\Admin\\": "admin/"
                },
                "psr-0": {
                    "Legacy_": "old/"
                }
            },
            "autoload-dev": {
                "psr-4": {
                    "Tests\\": "tests/",
                    "App\\": "dev-src/"
                }
            }
        }"#;
        let parsed = parse_composer_json("packages/web", json).unwrap();
        assert_eq!(parsed.dir, "packages/web");
        let app = parsed
            .entries
            .iter()
            .find(|e| e.prefix == "App\\" && e.standard == ComposerAutoloadStandard::Psr4)
            .unwrap();
        assert_eq!(
            app.paths,
            vec![
                "packages/web/src",
                "packages/web/legacy",
                "packages/web/dev-src"
            ]
        );
        let admin = parsed
            .entries
            .iter()
            .find(|e| e.prefix == "App\\Admin\\")
            .unwrap();
        assert_eq!(admin.paths, vec!["packages/web/admin"]);
        let legacy = parsed
            .entries
            .iter()
            .find(|e| e.prefix == "Legacy_" && e.standard == ComposerAutoloadStandard::Psr0)
            .unwrap();
        assert_eq!(legacy.paths, vec!["packages/web/old"]);
        let tests = parsed
            .entries
            .iter()
            .find(|e| e.prefix == "Tests\\")
            .unwrap();
        assert_eq!(tests.paths, vec!["packages/web/tests"]);
    }

    #[test]
    fn classmap_only_manifest_returns_ok_with_no_entries() {
        let json = r#"{
            "name": "acme/legacy",
            "autoload": {
                "classmap": ["src/"],
                "files": ["helpers.php"]
            }
        }"#;
        let parsed = parse_composer_json("", json).unwrap();
        assert!(parsed.entries.is_empty());
    }

    #[test]
    fn malformed_json_and_escaping_paths_are_rejected() {
        assert!(parse_composer_json("", "{not json").is_err());
        assert!(
            parse_composer_json("", r#"{"autoload":{"psr-4":{"App\\":"../outside"}}}"#).is_err()
        );
        assert!(parse_composer_json("", r#"{"autoload":{"psr-4":{"App\\":"/abs"}}}"#).is_err());
    }
}
