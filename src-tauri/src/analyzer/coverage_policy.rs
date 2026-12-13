use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::Value;

use crate::analyzer::coverage::{
    CoverageFamilyGate, CoverageFamilyStatus, CoverageFileGate, CoverageGateEvaluation,
    CoveragePolicyRule, CoverageTotals, FileCoverageSummary,
};
use crate::analyzer::language::LanguageDetector;

/// Repo-relative path to the declarative Waylode coverage policy file.
pub const POLICY_REL_PATH: &str = ".waylode/coverage-policy.json";

/// Hard upper bound on `.waylode/coverage-policy.json` size (64 KiB).
const MAX_POLICY_BYTES: usize = 64 * 1024;
/// Hard upper bound on statically discovered config files (256 KiB).
const MAX_CONFIG_BYTES: usize = 256 * 1024;
/// Maximum number of per-family rules accepted in a policy file.
const MAX_POLICY_FAMILIES: usize = 32;
/// Maximum number of path-scoped glob rules accepted in a policy file.
const MAX_POLICY_PATH_RULES: usize = 64;
/// Maximum length of a single glob pattern in characters.
const MAX_GLOB_PATTERN_LEN: usize = 256;
/// Step budget per glob evaluation to guarantee bounded scan latency.
const MAX_GLOB_STEPS: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
struct PathRule {
    glob: String,
    min_lines: f64,
    source: String,
}

#[derive(Debug, Clone, PartialEq)]
struct FamilyRule {
    family: String,
    min_lines: f64,
    source: String,
}

#[derive(Debug, Clone, PartialEq)]
struct ResolvedPolicy {
    source_kind: &'static str,
    sources: Vec<String>,
    notice: Option<String>,
    overall: Option<(f64, String)>,
    families: BTreeMap<String, FamilyRule>,
    paths: Vec<PathRule>,
}

impl ResolvedPolicy {
    fn none(notice: Option<String>) -> Self {
        Self {
            source_kind: "none",
            sources: Vec::new(),
            notice,
            overall: None,
            families: BTreeMap::new(),
            paths: Vec::new(),
        }
    }
}

/// Evaluates coverage gates for a repository scan.
///
/// Resolution order:
/// 1. `.waylode/coverage-policy.json` (strict schema validation; malformed files
///    emit a non-fatal notice and fall back to workspace defaults).
/// 2. Static config discovery (`scripts/check-coverage-floor.mjs`, `vitest.config.*`,
///    `jest.config.*`, `pyproject.toml`).
/// 3. No repository policy (`source_kind = "none"`), letting the frontend apply
///    workspace fallback thresholds from user preferences.
pub fn evaluate_coverage_gates(
    repo: &Path,
    family_statuses: &[CoverageFamilyStatus],
    files: &[FileCoverageSummary],
    overall: &CoverageTotals,
) -> CoverageGateEvaluation {
    let policy = load_policy(repo);
    evaluate_with_policy(&policy, family_statuses, files, overall)
}

fn load_policy(repo: &Path) -> ResolvedPolicy {
    let policy_path = repo.join(".waylode").join("coverage-policy.json");
    match std::fs::symlink_metadata(&policy_path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return ResolvedPolicy::none(Some(format!(
                    "Invalid {POLICY_REL_PATH}: must be a regular file; falling back to workspace defaults."
                )));
            }
            if meta.len() > MAX_POLICY_BYTES as u64 {
                return ResolvedPolicy::none(Some(format!(
                    "Invalid {POLICY_REL_PATH}: exceeds the {MAX_POLICY_BYTES}-byte limit; falling back to workspace defaults."
                )));
            }
            let Ok(canon) = policy_path.canonicalize() else {
                return ResolvedPolicy::none(Some(format!(
                    "Invalid {POLICY_REL_PATH}: could not resolve path; falling back to workspace defaults."
                )));
            };
            if !canon.starts_with(repo) {
                return ResolvedPolicy::none(Some(format!(
                    "Invalid {POLICY_REL_PATH}: path escapes repository root; falling back to workspace defaults."
                )));
            }
            let bytes = match crate::fs_entry::read_bounded_nofollow(&canon, MAX_POLICY_BYTES) {
                Ok(b) => b,
                Err(_) => {
                    return ResolvedPolicy::none(Some(format!(
                        "Invalid {POLICY_REL_PATH}: could not read file within {MAX_POLICY_BYTES} bytes; falling back to workspace defaults."
                    )));
                }
            };
            let text = match std::str::from_utf8(&bytes) {
                Ok(s) => s,
                Err(_) => {
                    return ResolvedPolicy::none(Some(format!(
                        "Invalid {POLICY_REL_PATH}: file is not valid UTF-8; falling back to workspace defaults."
                    )));
                }
            };
            match parse_policy_json(text) {
                Ok(policy) => policy,
                Err(reason) => ResolvedPolicy::none(Some(format!(
                    "Invalid {POLICY_REL_PATH}: {reason}; falling back to workspace defaults."
                ))),
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => discover_static_configs(repo),
        Err(_) => ResolvedPolicy::none(Some(format!(
            "Could not inspect {POLICY_REL_PATH}; falling back to workspace defaults."
        ))),
    }
}

/// Parses and strictly validates `.waylode/coverage-policy.json`.
fn parse_policy_json(text: &str) -> Result<ResolvedPolicy, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("malformed JSON ({e})"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "top-level value must be a JSON object".to_string())?;

    for key in obj.keys() {
        if !matches!(key.as_str(), "version" | "overall" | "families" | "paths") {
            return Err(format!("unknown top-level field \"{key}\""));
        }
    }

    if let Some(version) = obj.get("version") {
        let Some(v) = version.as_u64() else {
            return Err("\"version\" must be integer 1".to_string());
        };
        if v != 1 {
            return Err(format!("unsupported policy version {v} (expected 1)"));
        }
    }

    let overall = match obj.get("overall") {
        Some(val) => Some((
            parse_threshold_spec(val, "overall")?,
            POLICY_REL_PATH.to_string(),
        )),
        None => None,
    };

    let mut families: BTreeMap<String, FamilyRule> = BTreeMap::new();
    if let Some(fam_val) = obj.get("families") {
        let fam_obj = fam_val
            .as_object()
            .ok_or_else(|| "\"families\" must be a JSON object".to_string())?;
        if fam_obj.len() > MAX_POLICY_FAMILIES {
            return Err(format!(
                "\"families\" exceeds the maximum of {MAX_POLICY_FAMILIES} entries"
            ));
        }
        for (raw_key, rule_val) in fam_obj {
            let Some(canonical) = normalize_family_key(raw_key) else {
                return Err(format!("unknown coverage family \"{raw_key}\""));
            };
            if families.contains_key(canonical) {
                return Err(format!(
                    "duplicate family rule for \"{canonical}\" (from \"{raw_key}\")"
                ));
            }
            let min_lines = parse_threshold_spec(rule_val, &format!("families.{raw_key}"))?;
            families.insert(
                canonical.to_string(),
                FamilyRule {
                    family: canonical.to_string(),
                    min_lines,
                    source: POLICY_REL_PATH.to_string(),
                },
            );
        }
    }

    let mut paths: Vec<PathRule> = Vec::new();
    if let Some(paths_val) = obj.get("paths") {
        let arr = paths_val
            .as_array()
            .ok_or_else(|| "\"paths\" must be a JSON array".to_string())?;
        if arr.len() > MAX_POLICY_PATH_RULES {
            return Err(format!(
                "\"paths\" exceeds the maximum of {MAX_POLICY_PATH_RULES} rules"
            ));
        }
        for (idx, item) in arr.iter().enumerate() {
            let rule_obj = item
                .as_object()
                .ok_or_else(|| format!("paths[{idx}] must be a JSON object"))?;
            for key in rule_obj.keys() {
                if !matches!(key.as_str(), "glob" | "lines") {
                    return Err(format!("unknown field \"{key}\" in paths[{idx}]"));
                }
            }
            let glob_raw = rule_obj
                .get("glob")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("paths[{idx}].glob must be a string"))?;
            let glob = validate_glob_pattern(glob_raw, idx)?;
            let lines_val = rule_obj
                .get("lines")
                .ok_or_else(|| format!("paths[{idx}].lines is required"))?;
            let min_lines = parse_threshold_number(lines_val, &format!("paths[{idx}].lines"))?;
            paths.push(PathRule {
                glob,
                min_lines,
                source: POLICY_REL_PATH.to_string(),
            });
        }
    }

    if overall.is_none() && families.is_empty() && paths.is_empty() {
        return Err("policy defines no coverage rules".to_string());
    }

    Ok(ResolvedPolicy {
        source_kind: "policy",
        sources: vec![POLICY_REL_PATH.to_string()],
        notice: None,
        overall,
        families,
        paths,
    })
}

fn parse_threshold_spec(val: &Value, context: &str) -> Result<f64, String> {
    if val.is_number() {
        return parse_threshold_number(val, context);
    }
    let obj = val
        .as_object()
        .ok_or_else(|| format!("\"{context}\" must be a number or an object with \"lines\""))?;
    for key in obj.keys() {
        if key != "lines" {
            return Err(format!("unknown field \"{key}\" in \"{context}\""));
        }
    }
    let lines_val = obj
        .get("lines")
        .ok_or_else(|| format!("\"{context}.lines\" is required"))?;
    parse_threshold_number(lines_val, &format!("{context}.lines"))
}

fn parse_threshold_number(val: &Value, context: &str) -> Result<f64, String> {
    let Some(n) = val.as_f64() else {
        return Err(format!("\"{context}\" must be a number between 0 and 100"));
    };
    if !n.is_finite() || !(0.0..=100.0).contains(&n) {
        return Err(format!("\"{context}\" must be between 0 and 100 (got {n})"));
    }
    Ok(round1(n))
}

fn validate_glob_pattern(raw: &str, idx: usize) -> Result<String, String> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err(format!("paths[{idx}].glob cannot be empty"));
    }
    if trimmed.chars().count() > MAX_GLOB_PATTERN_LEN {
        return Err(format!(
            "paths[{idx}].glob exceeds {MAX_GLOB_PATTERN_LEN} characters"
        ));
    }
    if trimmed.starts_with('/') {
        return Err(format!("paths[{idx}].glob must be repository-relative"));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(format!("paths[{idx}].glob contains control characters"));
    }
    if trimmed.split('/').any(|seg| seg == "..") {
        return Err(format!(
            "paths[{idx}].glob cannot contain parent traversal (..)"
        ));
    }
    Ok(trimmed)
}

/// Normalizes a family or language alias to the canonical coverage family ID.
pub fn normalize_family_key(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "javascript" | "js" | "typescript" | "ts" | "tsx" | "jsx" | "svelte" | "vue" | "astro"
        | "frontend" => Some("javascript"),
        "rust" | "rs" => Some("rust"),
        "python" | "py" => Some("python"),
        "go" | "golang" => Some("go"),
        "jvm" | "java" | "kotlin" | "scala" | "groovy" => Some("jvm"),
        "native" | "c" | "c++" | "cpp" | "objective-c" | "objective-c++" | "zig" | "cuda" => {
            Some("native")
        }
        "swift" => Some("swift"),
        "dotnet" | "c#" | "csharp" | "f#" | "fsharp" => Some("dotnet"),
        "php" => Some("php"),
        "ruby" | "rb" => Some("ruby"),
        "dart" => Some("dart"),
        "beam" | "elixir" | "erlang" => Some("beam"),
        _ => None,
    }
}

fn read_repo_config_text(repo: &Path, rel: &str) -> Option<String> {
    let path = repo.join(rel);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_CONFIG_BYTES as u64 {
        return None;
    }
    let canon = path.canonicalize().ok()?;
    if !canon.starts_with(repo) {
        return None;
    }
    let bytes = crate::fs_entry::read_bounded_nofollow(&canon, MAX_CONFIG_BYTES).ok()?;
    String::from_utf8(bytes).ok()
}

/// Statically discovers coverage floors from common test/build config files
/// without executing repository code.
fn discover_static_configs(repo: &Path) -> ResolvedPolicy {
    let mut families: BTreeMap<String, FamilyRule> = BTreeMap::new();
    let mut sources: Vec<String> = Vec::new();

    // 1. scripts/check-coverage-floor.mjs (multi-family frontend + rust floors)
    let floor_rel = "scripts/check-coverage-floor.mjs";
    if let Some(text) = read_repo_config_text(repo, floor_rel) {
        let mut used = false;
        for (fam, min_lines) in parse_check_coverage_floor_mjs(&text) {
            families.entry(fam.to_string()).or_insert_with(|| {
                used = true;
                FamilyRule {
                    family: fam.to_string(),
                    min_lines,
                    source: floor_rel.to_string(),
                }
            });
        }
        if used {
            sources.push(floor_rel.to_string());
        }
    }

    // 2. vitest.config.* (javascript/typescript floor)
    if !families.contains_key("javascript") {
        for rel in [
            "vitest.config.ts",
            "vitest.config.mts",
            "vitest.config.js",
            "vitest.config.mjs",
            "vitest.config.cjs",
        ] {
            if let Some(text) = read_repo_config_text(repo, rel) {
                if let Some(lines) = parse_vitest_lines_threshold(&text) {
                    families.insert(
                        "javascript".to_string(),
                        FamilyRule {
                            family: "javascript".to_string(),
                            min_lines: lines,
                            source: rel.to_string(),
                        },
                    );
                    sources.push(rel.to_string());
                    break;
                }
            }
        }
    }

    // 3. jest.config.* (javascript/typescript floor)
    if !families.contains_key("javascript") {
        for rel in [
            "jest.config.ts",
            "jest.config.js",
            "jest.config.mjs",
            "jest.config.cjs",
            "jest.config.json",
        ] {
            if let Some(text) = read_repo_config_text(repo, rel) {
                if let Some(lines) = parse_jest_lines_threshold(&text) {
                    families.insert(
                        "javascript".to_string(),
                        FamilyRule {
                            family: "javascript".to_string(),
                            min_lines: lines,
                            source: rel.to_string(),
                        },
                    );
                    sources.push(rel.to_string());
                    break;
                }
            }
        }
    }

    // 4. pyproject.toml ([tool.coverage.report] fail_under)
    if !families.contains_key("python") {
        let py_rel = "pyproject.toml";
        if let Some(text) = read_repo_config_text(repo, py_rel) {
            if let Some(lines) = parse_pyproject_fail_under(&text) {
                families.insert(
                    "python".to_string(),
                    FamilyRule {
                        family: "python".to_string(),
                        min_lines: lines,
                        source: py_rel.to_string(),
                    },
                );
                sources.push(py_rel.to_string());
            }
        }
    }

    if families.is_empty() {
        return ResolvedPolicy::none(None);
    }

    ResolvedPolicy {
        source_kind: "discovered",
        sources,
        notice: None,
        overall: None,
        families,
        paths: Vec::new(),
    }
}

/// Extracts `frontend.lines` and `rust.lines` from `DEFAULT_THRESHOLDS` in
/// `scripts/check-coverage-floor.mjs`.
fn parse_check_coverage_floor_mjs(source: &str) -> Vec<(&'static str, f64)> {
    let mut found = Vec::new();
    let Some(idx) = source.find("DEFAULT_THRESHOLDS") else {
        return found;
    };
    let tail = &source[idx..];
    let Some(block) = extract_brace_block(tail) else {
        return found;
    };
    if let Some(lines) = extract_named_nested_lines(block, "frontend") {
        found.push(("javascript", lines));
    }
    if let Some(lines) = extract_named_nested_lines(block, "rust") {
        found.push(("rust", lines));
    }
    found
}

/// Extracts `coverage.thresholds.lines` from a `vitest.config.*` file.
fn parse_vitest_lines_threshold(source: &str) -> Option<f64> {
    let stripped = strip_js_comments(source);
    let search_region = find_property_block(&stripped, "coverage").unwrap_or(stripped.as_str());
    let thresholds_block = find_property_block(search_region, "thresholds")?;
    extract_js_number_property(thresholds_block, "lines")
}

/// Extracts `coverageThreshold.global.lines` from a `jest.config.*` file.
fn parse_jest_lines_threshold(source: &str) -> Option<f64> {
    let stripped = strip_js_comments(source);
    let ct_block = find_property_block(&stripped, "coverageThreshold")?;
    let global_block = find_property_block(ct_block, "global")?;
    extract_js_number_property(global_block, "lines")
}

/// Extracts `fail_under` from `[tool.coverage.report]` in `pyproject.toml`.
fn parse_pyproject_fail_under(source: &str) -> Option<f64> {
    let mut in_section = false;
    for raw_line in source.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let header = header.trim();
            in_section = header == "tool.coverage.report";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            if key.trim() == "fail_under" {
                let parsed = val.trim().parse::<f64>().ok()?;
                if parsed.is_finite() && (0.0..=100.0).contains(&parsed) {
                    return Some(round1(parsed));
                }
            }
        }
    }
    None
}

fn strip_js_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            in_str = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

fn extract_named_nested_lines(block: &str, name: &str) -> Option<f64> {
    let inner = find_property_block(block, name)?;
    extract_js_number_property(inner, "lines")
}

/// Finds `<key> : ... { ... }` (supporting `Object.freeze({ ... })` and quoted keys)
/// and returns the slice inside the matching `{ ... }`.
fn find_property_block<'a>(source: &'a str, key: &str) -> Option<&'a str> {
    let bytes = source.as_bytes();
    let key_bytes = key.as_bytes();
    let mut i = 0;
    while i + key_bytes.len() < bytes.len() {
        if &bytes[i..i + key_bytes.len()] == key_bytes {
            let prev_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let end = i + key_bytes.len();
            let next_ok = end < bytes.len() && !is_ident_byte(bytes[end]);
            if prev_ok && next_ok {
                let mut j = end;
                // Allow closing quote for JSON-style `"key": {`
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    j += 1;
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b':' {
                    if let Some(block) = extract_brace_block(&source[j + 1..]) {
                        return Some(block);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn extract_brace_block(source: &str) -> Option<&str> {
    let start = source.find('{')?;
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&source[start + 1..i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn extract_js_number_property(block: &str, key: &str) -> Option<f64> {
    let bytes = block.as_bytes();
    let key_bytes = key.as_bytes();
    let mut i = 0;
    while i + key_bytes.len() < bytes.len() {
        if &bytes[i..i + key_bytes.len()] == key_bytes {
            let prev_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let end = i + key_bytes.len();
            let next_ok = end < bytes.len() && !is_ident_byte(bytes[end]);
            if prev_ok && next_ok {
                let mut j = end;
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    j += 1;
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b':' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let num_start = j;
                    while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                        j += 1;
                    }
                    if j > num_start {
                        if let Ok(val) = block[num_start..j].parse::<f64>() {
                            if val.is_finite() && (0.0..=100.0).contains(&val) {
                                return Some(round1(val));
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn evaluate_with_policy(
    policy: &ResolvedPolicy,
    family_statuses: &[CoverageFamilyStatus],
    files: &[FileCoverageSummary],
    overall: &CoverageTotals,
) -> CoverageGateEvaluation {
    let mut rules: Vec<CoveragePolicyRule> = Vec::new();
    if let Some((min_lines, ref source)) = policy.overall {
        rules.push(CoveragePolicyRule {
            scope: "overall".to_string(),
            target: "overall".to_string(),
            min_lines,
            source: source.clone(),
        });
    }
    for fam in policy.families.values() {
        rules.push(CoveragePolicyRule {
            scope: "family".to_string(),
            target: fam.family.clone(),
            min_lines: fam.min_lines,
            source: fam.source.clone(),
        });
    }
    for pr in &policy.paths {
        rules.push(CoveragePolicyRule {
            scope: "path".to_string(),
            target: pr.glob.clone(),
            min_lines: pr.min_lines,
            source: pr.source.clone(),
        });
    }

    // Evaluate per-file gates for every measured file matched by a rule.
    // Precedence: last matching path glob -> family rule -> overall rule.
    let mut file_gates: Vec<CoverageFileGate> = Vec::new();
    let mut failing_files_by_family: HashMap<String, usize> = HashMap::new();
    let mut path_gate_failed = false;

    for file in files {
        if file.lines_found == 0 {
            continue;
        }
        let family = LanguageDetector::coverage_family(&file.language).unwrap_or("other");
        let matched = policy
            .paths
            .iter()
            .rev()
            .find(|rule| glob_matches(&rule.glob, &file.path))
            .map(|rule| ("path", rule.glob.as_str(), rule.min_lines))
            .or_else(|| {
                policy
                    .families
                    .get(family)
                    .map(|rule| ("family", rule.family.as_str(), rule.min_lines))
            })
            .or_else(|| {
                policy
                    .overall
                    .as_ref()
                    .map(|(min_lines, _)| ("overall", "overall", *min_lines))
            });

        if let Some((rule_scope, rule_target, required)) = matched {
            let delta = round1(file.percentage - required);
            let passed = file.percentage + 1e-9 >= required;
            if !passed {
                *failing_files_by_family
                    .entry(family.to_string())
                    .or_insert(0) += 1;
                if rule_scope == "path" {
                    path_gate_failed = true;
                }
            }
            file_gates.push(CoverageFileGate {
                path: file.path.clone(),
                family: family.to_string(),
                actual: file.percentage,
                required,
                delta,
                passed,
                rule_scope: rule_scope.to_string(),
                rule_target: rule_target.to_string(),
            });
        }
    }

    // Evaluate per-family gates for every configured family rule.
    let mut family_gates: Vec<CoverageFamilyGate> = Vec::new();
    for fam_rule in policy.families.values() {
        let mut found = 0usize;
        let mut hit = 0usize;
        let mut lang_lines: HashMap<&str, usize> = HashMap::new();
        for file in files {
            if LanguageDetector::coverage_family(&file.language) == Some(fam_rule.family.as_str()) {
                found += file.lines_found;
                hit += file.lines_hit;
                if file.lines_found > 0 {
                    *lang_lines.entry(file.language.as_str()).or_insert(0) += file.lines_found;
                }
            }
        }
        let totals = CoverageTotals::from_counts(found, hit);
        let measured = found > 0;
        let actual = totals.percentage;
        let delta = round1(actual - fam_rule.min_lines);
        let passed = measured && actual + 1e-9 >= fam_rule.min_lines;
        let label = family_display_label(&fam_rule.family, &lang_lines, family_statuses);
        let failing_files = failing_files_by_family
            .get(&fam_rule.family)
            .copied()
            .unwrap_or(0);

        family_gates.push(CoverageFamilyGate {
            family: fam_rule.family.clone(),
            label,
            actual,
            required: fam_rule.min_lines,
            delta,
            passed,
            measured,
            lines_found: found,
            lines_hit: hit,
            failing_files,
            source: fam_rule.source.clone(),
        });
    }

    let (overall_required, overall_delta, overall_passed) =
        if let Some((required, _)) = &policy.overall {
            let measured = overall.lines_found > 0;
            let delta = round1(overall.percentage - *required);
            let passed = measured && overall.percentage + 1e-9 >= *required;
            (Some(*required), Some(delta), Some(passed))
        } else {
            (None, None, None)
        };

    let failing_family_count = family_gates.iter().filter(|g| !g.passed).count();
    let failing_file_count = file_gates.iter().filter(|g| !g.passed).count();
    let passed = overall_passed.unwrap_or(true) && failing_family_count == 0 && !path_gate_failed;

    CoverageGateEvaluation {
        source_kind: policy.source_kind.to_string(),
        sources: policy.sources.clone(),
        notice: policy.notice.clone(),
        overall_required,
        overall_delta,
        overall_passed,
        passed,
        failing_family_count,
        failing_file_count,
        rules,
        families: family_gates,
        files: file_gates,
    }
}

fn family_display_label(
    family: &str,
    lang_lines: &HashMap<&str, usize>,
    statuses: &[CoverageFamilyStatus],
) -> String {
    if !lang_lines.is_empty() {
        let mut ranked: Vec<(&str, usize)> = lang_lines.iter().map(|(&k, &v)| (k, v)).collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        if ranked.len() == 1 {
            return ranked[0].0.to_string();
        }
        return ranked
            .into_iter()
            .take(2)
            .map(|(lang, _)| lang)
            .collect::<Vec<_>>()
            .join(" / ");
    }
    if let Some(status) = statuses.iter().find(|s| s.family == family) {
        if status.languages.len() == 1 {
            return status.languages[0].clone();
        }
    }
    match family {
        "javascript" => "TypeScript / JavaScript".to_string(),
        "rust" => "Rust".to_string(),
        "python" => "Python".to_string(),
        "go" => "Go".to_string(),
        "jvm" => "JVM".to_string(),
        "native" => "C / C++".to_string(),
        "swift" => "Swift".to_string(),
        "dotnet" => ".NET".to_string(),
        "php" => "PHP".to_string(),
        "ruby" => "Ruby".to_string(),
        "dart" => "Dart".to_string(),
        "beam" => "Elixir / Erlang".to_string(),
        other => other.to_string(),
    }
}

fn round1(value: f64) -> f64 {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

/// Bounded path-segment glob matcher supporting `*`, `?`, and `**`.
///
/// `*` and `?` match within a single path segment; `**` matches zero or more
/// path segments. A hard step budget prevents adversarial backtracking.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    let norm_pat = pattern.replace('\\', "/");
    let norm_path = path.replace('\\', "/");
    let pat_segs: Vec<&str> = norm_pat.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = norm_path.split('/').filter(|s| !s.is_empty()).collect();
    let mut steps = 0usize;
    match_segments(&pat_segs, &path_segs, &mut steps)
}

fn match_segments(pat: &[&str], path: &[&str], steps: &mut usize) -> bool {
    *steps += 1;
    if *steps > MAX_GLOB_STEPS {
        return false;
    }
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // Collapse consecutive `**` segments.
            let mut next = 1;
            while next < pat.len() && pat[next] == "**" {
                next += 1;
            }
            if match_segments(&pat[next..], path, steps) {
                return true;
            }
            !path.is_empty() && match_segments(&pat[next - 1..], &path[1..], steps)
        }
        (Some(p), Some(s)) => {
            match_segment_chars(p, s, steps) && match_segments(&pat[1..], &path[1..], steps)
        }
        _ => false,
    }
}

fn match_segment_chars(pattern: &str, segment: &str, steps: &mut usize) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = segment.chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_p, mut star_s) = (None, 0usize);
    while si < s.len() {
        *steps += 1;
        if *steps > MAX_GLOB_STEPS {
            return false;
        }
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_s = si;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_s += 1;
            si = star_s;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, language: &str, hit: usize, found: usize) -> FileCoverageSummary {
        let totals = CoverageTotals::from_counts(found, hit);
        FileCoverageSummary {
            path: path.to_string(),
            language: language.to_string(),
            color_hex: "#000000".to_string(),
            lines_found: totals.lines_found,
            lines_hit: totals.lines_hit,
            percentage: totals.percentage,
            branches_found: totals.branches_found,
            branches_hit: totals.branches_hit,
            branch_percentage: totals.branch_percentage,
            functions_found: totals.functions_found,
            functions_hit: totals.functions_hit,
            function_percentage: totals.function_percentage,
        }
    }

    #[test]
    fn parses_valid_policy_with_families_overall_and_paths() {
        let raw = r#"{
            "version": 1,
            "overall": { "lines": 80 },
            "families": {
                "typescript": { "lines": 90 },
                "rust": { "lines": 80 }
            },
            "paths": [
                { "glob": "src/lib/security/**", "lines": 95 }
            ]
        }"#;
        let policy = parse_policy_json(raw).expect("valid policy");
        assert_eq!(policy.source_kind, "policy");
        assert_eq!(policy.overall.as_ref().map(|(v, _)| *v), Some(80.0));
        assert_eq!(policy.families["javascript"].min_lines, 90.0);
        assert_eq!(policy.families["rust"].min_lines, 80.0);
        assert_eq!(policy.paths.len(), 1);
        assert_eq!(policy.paths[0].glob, "src/lib/security/**");
        assert_eq!(policy.paths[0].min_lines, 95.0);
    }

    #[test]
    fn rejects_invalid_policy_schemas_and_bounds() {
        assert!(parse_policy_json("{bad json").is_err());
        assert!(parse_policy_json(r#"{"version": 2, "overall": 80}"#).is_err());
        assert!(parse_policy_json(r#"{"unknown": true, "overall": 80}"#).is_err());
        assert!(parse_policy_json(r#"{"overall": 105}"#).is_err());
        assert!(parse_policy_json(r#"{"overall": -1}"#).is_err());
        assert!(parse_policy_json(r#"{"families": {"cobol": 80}}"#).is_err());
        assert!(
            parse_policy_json(r#"{"families": {"ts": 90, "javascript": 85}}"#).is_err(),
            "duplicate canonical family must fail"
        );
        assert!(
            parse_policy_json(r#"{"paths": [{"glob": "../escape/**", "lines": 90}]}"#).is_err()
        );
        assert!(parse_policy_json(r#"{"paths": [{"glob": "/abs.ts", "lines": 90}]}"#).is_err());
        assert!(parse_policy_json(r#"{}"#).is_err());

        let too_many_paths: Vec<String> = (0..=MAX_POLICY_PATH_RULES)
            .map(|i| format!(r#"{{"glob": "src/f{i}.ts", "lines": 80}}"#))
            .collect();
        let raw = format!(r#"{{"paths": [{}]}}"#, too_many_paths.join(","));
        assert!(parse_policy_json(&raw).is_err());
    }

    #[test]
    fn glob_matcher_handles_single_double_star_and_question() {
        assert!(glob_matches("src/**/*.ts", "src/a.ts"));
        assert!(glob_matches("src/**/*.ts", "src/lib/coverage/format.ts"));
        assert!(!glob_matches("src/*.ts", "src/lib/format.ts"));
        assert!(glob_matches("src/*.ts", "src/main.ts"));
        assert!(glob_matches("src/?.ts", "src/a.ts"));
        assert!(!glob_matches("src/?.ts", "src/ab.ts"));
        assert!(glob_matches("src/security/**", "src/security/auth.rs"));
        assert!(glob_matches("src/security/**", "src/security/deep/mod.rs"));
        assert!(!glob_matches("src/security/**", "src/other/auth.rs"));
    }

    #[test]
    fn evaluates_separate_typescript_and_rust_gates_with_exact_deltas() {
        let policy = parse_policy_json(
            r#"{
                "version": 1,
                "families": {
                    "typescript": { "lines": 90 },
                    "rust": { "lines": 80 }
                },
                "paths": [
                    { "glob": "src/security/**", "lines": 95 }
                ]
            }"#,
        )
        .unwrap();

        let files = vec![
            file("src/app.ts", "TypeScript", 882, 1000), // 88.2% (< 90%)
            file("src/security/auth.ts", "TypeScript", 90, 100), // 90.0% (< 95% path rule)
            file("src-tauri/src/lib.rs", "Rust", 813, 1000), // 81.3% (>= 80%)
        ];
        let overall = CoverageTotals::from_counts(2100, 1785);
        let eval = evaluate_with_policy(&policy, &[], &files, &overall);

        assert_eq!(eval.source_kind, "policy");
        assert!(!eval.passed);
        assert_eq!(eval.failing_family_count, 1);
        assert_eq!(eval.failing_file_count, 2);

        let ts_gate = eval
            .families
            .iter()
            .find(|g| g.family == "javascript")
            .unwrap();
        assert_eq!(ts_gate.label, "TypeScript");
        assert_eq!(ts_gate.required, 90.0);
        assert!(!ts_gate.passed);
        assert_eq!(ts_gate.failing_files, 2);

        let rs_gate = eval.families.iter().find(|g| g.family == "rust").unwrap();
        assert_eq!(rs_gate.label, "Rust");
        assert_eq!(rs_gate.actual, 81.3);
        assert_eq!(rs_gate.required, 80.0);
        assert_eq!(rs_gate.delta, 1.3);
        assert!(rs_gate.passed);
        assert_eq!(rs_gate.failing_files, 0);

        let sec_file = eval
            .files
            .iter()
            .find(|f| f.path == "src/security/auth.ts")
            .unwrap();
        assert_eq!(sec_file.rule_scope, "path");
        assert_eq!(sec_file.required, 95.0);
        assert_eq!(sec_file.delta, -5.0);
        assert!(!sec_file.passed);
    }

    #[test]
    fn discovers_vitest_jest_pyproject_and_floor_script() {
        let floor_src = r#"
            export const DEFAULT_THRESHOLDS = Object.freeze({
              frontend: Object.freeze({ lines: 90, branches: 85 }),
              rust: Object.freeze({ lines: 80 }),
            });
        "#;
        assert_eq!(
            parse_check_coverage_floor_mjs(floor_src),
            vec![("javascript", 90.0), ("rust", 80.0)]
        );

        let vitest_src = r#"
            export default defineConfig({
              test: {
                coverage: {
                  // lines: 12
                  thresholds: {
                    lines: 92.5,
                    branches: 85,
                  },
                },
              },
            });
        "#;
        assert_eq!(parse_vitest_lines_threshold(vitest_src), Some(92.5));

        let jest_src = r#"
            module.exports = {
              coverageThreshold: {
                global: {
                  "lines": 88,
                },
              },
            };
        "#;
        assert_eq!(parse_jest_lines_threshold(jest_src), Some(88.0));

        let pyproject = r#"
            [tool.pytest.ini_options]
            addopts = "-q"

            [tool.coverage.report]
            fail_under = 85.5 # comment
        "#;
        assert_eq!(parse_pyproject_fail_under(pyproject), Some(85.5));
    }

    #[test]
    fn malformed_policy_file_surfaces_non_fatal_notice_and_falls_back() {
        let dir =
            std::env::temp_dir().join(format!("waylode-policy-malformed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".waylode")).unwrap();
        std::fs::write(
            dir.join(".waylode").join("coverage-policy.json"),
            "{ not valid json",
        )
        .unwrap();
        let canon = dir.canonicalize().unwrap();
        let eval = evaluate_coverage_gates(&canon, &[], &[], &CoverageTotals::default());
        assert_eq!(eval.source_kind, "none");
        assert!(eval.sources.is_empty());
        assert!(eval
            .notice
            .as_deref()
            .unwrap_or("")
            .contains("Invalid .waylode/coverage-policy.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
