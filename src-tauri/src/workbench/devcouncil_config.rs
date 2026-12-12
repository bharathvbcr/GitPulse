//! Versioned `.devcouncil/config.yaml` review and optional BYOK provider parser
//! and validator loaded at workspace open.
//!
//! Edition boundary invariants (Waylode Primary):
//! - Zero sign-in, zero local paywalls, zero telemetry.
//! - BYOK compute (local loopback endpoints such as Ollama/vLLM or user-supplied
//!   AWS Bedrock credentials) is explicitly allowed.
//! - Retired `openrouter` / `qwen/qwen3-max` model blocks are rejected with an
//!   actionable validation diagnostic.

use super::WorkbenchError;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Current supported `review.schema_version` in `.devcouncil/config.yaml`.
pub const REVIEW_CONFIG_SCHEMA_VERSION: u32 = 1;

/// Supported BYOK provider backends for local inspect-mode pre-review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ByokProviderKind {
    #[default]
    Static,
    Local,
    Bedrock,
}

/// Optional BYOK provider settings under `review.byok`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByokProviderConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub provider: ByokProviderKind,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub api_key_env: String,
}

impl Default for ByokProviderConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: ByokProviderKind::Local,
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model: "qwen2.5-coder:14b".into(),
            region: "us-east-1".into(),
            api_key_env: "AWS_BEARER_TOKEN_BEDROCK".into(),
        }
    }
}

/// Validated `review:` block from `<repo>/.devcouncil/config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevCouncilReviewConfig {
    pub schema_version: u32,
    pub mode: String,
    pub read_only: bool,
    pub block_approval_on_critical: bool,
    pub redact_secrets: bool,
    pub byok: ByokProviderConfig,
    /// True when `.devcouncil/config.yaml` existed and carried a `review:` block.
    pub loaded_from_file: bool,
    /// Human-readable summary of the active execution mode (e.g. `Static · Read-only`
    /// or `Bedrock / Local · Read-only`).
    pub provider_label: String,
}

impl Default for DevCouncilReviewConfig {
    fn default() -> Self {
        Self {
            schema_version: REVIEW_CONFIG_SCHEMA_VERSION,
            mode: "inspect".into(),
            read_only: true,
            block_approval_on_critical: true,
            redact_secrets: true,
            byok: ByokProviderConfig::default(),
            loaded_from_file: false,
            provider_label: "Static · Read-only".into(),
        }
    }
}

impl DevCouncilReviewConfig {
    pub fn compute_provider_label(&self) -> String {
        if !self.byok.enabled || self.byok.provider == ByokProviderKind::Static {
            return "Static · Read-only".into();
        }
        match self.byok.provider {
            ByokProviderKind::Static => "Static · Read-only".into(),
            ByokProviderKind::Local => format!(
                "Local ({}) · Read-only",
                if self.byok.model.trim().is_empty() {
                    "Ollama"
                } else {
                    self.byok.model.trim()
                }
            ),
            ByokProviderKind::Bedrock => format!(
                "Bedrock ({}) · Read-only",
                if self.byok.region.trim().is_empty() {
                    "us-east-1"
                } else {
                    self.byok.region.trim()
                }
            ),
        }
    }
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        // Strip inline comments that follow whitespace.
        match trimmed.find(" #") {
            Some(idx) => trimmed[..idx].trim().to_string(),
            None => trimmed.to_string(),
        }
    }
}

fn parse_yaml_bool(raw: &str, field: &str) -> Result<bool, WorkbenchError> {
    match unquote_yaml_scalar(raw).to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(WorkbenchError::new(
            "invalid_devcouncil_config",
            format!("invalid boolean for '{field}': '{other}'"),
        )),
    }
}

fn is_loopback_endpoint(endpoint: &str) -> bool {
    let Ok(parsed) = url::Url::parse(endpoint) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    matches!(
        parsed.host_str(),
        Some("localhost") | Some("127.0.0.1") | Some("::1") | Some("[::1]")
    )
}

/// Parses and validates `.devcouncil/config.yaml` content.
pub fn parse_and_validate_review_yaml(
    yaml_text: &str,
) -> Result<DevCouncilReviewConfig, WorkbenchError> {
    // Reject retired OpenRouter / qwen/qwen3-max references anywhere in active YAML lines.
    for (idx, raw_line) in yaml_text.lines().enumerate() {
        let stripped = raw_line.trim();
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        let lower = stripped.to_ascii_lowercase();
        if lower.contains("provider: openrouter")
            || lower.contains("provider: \"openrouter\"")
            || lower.contains("provider: 'openrouter'")
            || lower.contains("qwen/qwen3-max")
        {
            return Err(WorkbenchError::new(
                "retired_model_config",
                format!(
                    ".devcouncil/config.yaml line {} references retired OpenRouter / qwen/qwen3-max configuration; migrate to versioned `review:` with `local` or `bedrock` BYOK provider",
                    idx + 1
                ),
            ));
        }
    }

    let mut config = DevCouncilReviewConfig::default();
    let mut in_review = false;
    let mut review_indent: Option<usize> = None;
    let mut in_byok = false;
    let mut byok_indent: Option<usize> = None;
    let mut saw_review = false;

    for raw_line in yaml_text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();

        if indent == 0 {
            if trimmed == "review:" {
                in_review = true;
                saw_review = true;
                review_indent = None;
                in_byok = false;
                byok_indent = None;
            } else {
                in_review = false;
                in_byok = false;
            }
            continue;
        }

        if !in_review {
            continue;
        }

        if review_indent.is_none() {
            review_indent = Some(indent);
        }
        let base_indent = review_indent.unwrap_or(2);

        if in_byok {
            if indent <= base_indent {
                in_byok = false;
                byok_indent = None;
            } else {
                if byok_indent.is_none() {
                    byok_indent = Some(indent);
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    let key = k.trim();
                    let val = unquote_yaml_scalar(v);
                    match key {
                        "enabled" => {
                            config.byok.enabled = parse_yaml_bool(&val, "review.byok.enabled")?
                        }
                        "provider" => {
                            config.byok.provider = match val.to_ascii_lowercase().as_str() {
                                "static" => ByokProviderKind::Static,
                                "local" | "ollama" => ByokProviderKind::Local,
                                "bedrock" | "aws_bedrock" => ByokProviderKind::Bedrock,
                                "openrouter" => {
                                    return Err(WorkbenchError::new(
                                        "retired_model_config",
                                        "openrouter is retired; use `local` or `bedrock` under review.byok.provider",
                                    ));
                                }
                                other => {
                                    return Err(WorkbenchError::new(
                                        "invalid_devcouncil_config",
                                        format!("unsupported review.byok.provider '{other}' (expected static, local, or bedrock)"),
                                    ));
                                }
                            };
                        }
                        "endpoint" => config.byok.endpoint = val,
                        "model" => config.byok.model = val,
                        "region" => config.byok.region = val,
                        "api_key_env" => config.byok.api_key_env = val,
                        _ => {}
                    }
                }
                continue;
            }
        }

        if trimmed == "byok:" {
            in_byok = true;
            byok_indent = None;
            continue;
        }

        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = unquote_yaml_scalar(v);
            match key {
                "schema_version" => {
                    config.schema_version = val.parse::<u32>().map_err(|_| {
                        WorkbenchError::new(
                            "invalid_devcouncil_config",
                            format!("invalid review.schema_version '{val}'"),
                        )
                    })?;
                }
                "mode" => config.mode = val,
                "read_only" => config.read_only = parse_yaml_bool(&val, "review.read_only")?,
                "block_approval_on_critical" => {
                    config.block_approval_on_critical =
                        parse_yaml_bool(&val, "review.block_approval_on_critical")?;
                }
                "redact_secrets" => {
                    config.redact_secrets = parse_yaml_bool(&val, "review.redact_secrets")?;
                }
                _ => {}
            }
        }
    }

    config.loaded_from_file = saw_review;
    validate_review_config(&config)?;
    config.provider_label = config.compute_provider_label();
    Ok(config)
}

/// Validates invariants on a parsed [`DevCouncilReviewConfig`].
pub fn validate_review_config(config: &DevCouncilReviewConfig) -> Result<(), WorkbenchError> {
    if config.schema_version != REVIEW_CONFIG_SCHEMA_VERSION {
        return Err(WorkbenchError::new(
            "invalid_devcouncil_config",
            format!(
                "unsupported review.schema_version {} (expected {REVIEW_CONFIG_SCHEMA_VERSION})",
                config.schema_version
            ),
        ));
    }
    if config.mode != "inspect" {
        return Err(WorkbenchError::new(
            "invalid_devcouncil_config",
            format!("review.mode must be 'inspect', got '{}'", config.mode),
        ));
    }
    if !config.read_only {
        return Err(WorkbenchError::new(
            "invalid_devcouncil_config",
            "review.read_only must be true in Waylode Primary inspect mode",
        ));
    }
    if !config.redact_secrets {
        return Err(WorkbenchError::new(
            "invalid_devcouncil_config",
            "review.redact_secrets must remain enabled",
        ));
    }
    if config.byok.enabled {
        match config.byok.provider {
            ByokProviderKind::Static => {}
            ByokProviderKind::Local => {
                if !is_loopback_endpoint(&config.byok.endpoint) {
                    return Err(WorkbenchError::new(
                        "invalid_devcouncil_config",
                        format!(
                            "review.byok.endpoint '{}' must be a loopback http(s) URL (127.0.0.1, localhost, or ::1) for local BYOK provider",
                            config.byok.endpoint
                        ),
                    ));
                }
                if config.byok.model.trim().is_empty() {
                    return Err(WorkbenchError::new(
                        "invalid_devcouncil_config",
                        "review.byok.model must be non-empty when local BYOK is enabled",
                    ));
                }
            }
            ByokProviderKind::Bedrock => {
                if config.byok.region.trim().is_empty()
                    || !config
                        .byok
                        .region
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(WorkbenchError::new(
                        "invalid_devcouncil_config",
                        format!("invalid AWS Bedrock region '{}'", config.byok.region),
                    ));
                }
                if config.byok.model.trim().is_empty() {
                    return Err(WorkbenchError::new(
                        "invalid_devcouncil_config",
                        "review.byok.model must be non-empty when Bedrock BYOK is enabled",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Loads and validates `<repo>/.devcouncil/config.yaml`. Returns default
/// read-only static config if the file does not exist.
pub fn load_and_validate_review_config(
    repo_path: &Path,
) -> Result<DevCouncilReviewConfig, WorkbenchError> {
    let path = repo_path.join(".devcouncil").join("config.yaml");
    if !path.exists() {
        return Ok(DevCouncilReviewConfig::default());
    }
    let content = std::fs::read_to_string(&path).map_err(|e| {
        WorkbenchError::new(
            "config_read_error",
            format!("failed to read .devcouncil/config.yaml: {e}"),
        )
    })?;
    parse_and_validate_review_yaml(&content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_devcouncil_config_validates_without_retired_openrouter() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().expect("repo root");
        let cfg = load_and_validate_review_config(repo_root)
            .expect(".devcouncil/config.yaml must validate cleanly");
        assert!(cfg.loaded_from_file);
        assert_eq!(cfg.schema_version, 1);
        assert_eq!(cfg.mode, "inspect");
        assert!(cfg.read_only);
        assert!(cfg.block_approval_on_critical);
        assert!(cfg.redact_secrets);
    }

    #[test]
    fn rejects_retired_openrouter_and_qwen_models() {
        let legacy = "models:\n  provider: openrouter\n  roles:\n    arbiter:\n      model: qwen/qwen3-max\n";
        let err = parse_and_validate_review_yaml(legacy).unwrap_err();
        assert_eq!(err.code, "retired_model_config");
    }

    #[test]
    fn validates_local_and_bedrock_byok_configs() {
        let local_yaml = r#"
review:
  schema_version: 1
  mode: inspect
  read_only: true
  block_approval_on_critical: true
  redact_secrets: true
  byok:
    enabled: true
    provider: local
    endpoint: http://127.0.0.1:11434/v1
    model: llama3.2:latest
"#;
        let cfg = parse_and_validate_review_yaml(local_yaml).unwrap();
        assert!(cfg.byok.enabled);
        assert_eq!(cfg.byok.provider, ByokProviderKind::Local);
        assert!(cfg.provider_label.contains("Local"));

        let bad_local =
            local_yaml.replace("http://127.0.0.1:11434/v1", "https://evil.example.com/v1");
        assert_eq!(
            parse_and_validate_review_yaml(&bad_local).unwrap_err().code,
            "invalid_devcouncil_config"
        );

        let bedrock_yaml = r#"
review:
  schema_version: 1
  mode: inspect
  read_only: true
  block_approval_on_critical: true
  redact_secrets: true
  byok:
    enabled: true
    provider: bedrock
    region: us-west-2
    model: anthropic.claude-3-5-sonnet-20241022-v2:0
    api_key_env: AWS_BEARER_TOKEN_BEDROCK
"#;
        let bcfg = parse_and_validate_review_yaml(bedrock_yaml).unwrap();
        assert_eq!(bcfg.byok.provider, ByokProviderKind::Bedrock);
        assert!(bcfg.provider_label.contains("Bedrock"));
    }

    #[test]
    fn rejects_non_read_only_mode() {
        let bad = "review:\n  schema_version: 1\n  mode: inspect\n  read_only: false\n";
        let err = parse_and_validate_review_yaml(bad).unwrap_err();
        assert_eq!(err.code, "invalid_devcouncil_config");
    }
}
