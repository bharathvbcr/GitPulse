//! Local event-driven and scheduled automation engine.
//!
//! Loads declarative rules from `<repo>/.gitpulse/automations.json` (repository-scoped)
//! and `~/.config/waylode/automations.json` (user-scoped).
//!
//! Mandatory safety invariants before ANY automation rule can be admitted:
//! 1. **Byte-for-byte human approval for repo rules**: every repository-scoped rules file
//!    must match an explicit SHA-256 approval record stored outside the repository.
//!    A single-byte edit invalidates approval until re-approved by a human.
//! 2. **Manvi command gate**: every command action is judged through [`CommandGate`]
//!    (fail-closed if refused or unavailable).
//! 3. **Host Load Governor admission**: reads [`HostLoadVerdict`] via
//!    [`LoadVerdictReader`] / [`LoadGovernorGate`] and defers automation execution
//!    whenever `admit == false`, `shed_background == true`, or `tier == HostLoadTier::Severe`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Narrow representation of `sysload::Tier` for Host Load Governor admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostLoadTier {
    Normal,
    Elevated,
    Severe,
}

/// Narrow representation of `sysload::PublishedVerdict` (`host-load.v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostLoadVerdict {
    pub tier: HostLoadTier,
    pub admit: bool,
    pub shed_background: bool,
}

/// Narrow host seam for reading `sysload::PublishedVerdict` snapshots.
pub trait LoadVerdictReader {
    /// Returns `Ok(None)` when Host Load Governor is disabled, `Ok(Some(verdict))`
    /// when a verdict is available, or `Err(reason)` when the snapshot/verdict is
    /// unavailable (fail-closed).
    fn read_verdict(&self) -> Result<Option<HostLoadVerdict>, String>;
}

/// Origin of an automation rule set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleScope {
    /// Loaded from `<repo>/.gitpulse/automations.json`. Requires byte-for-byte human approval!
    Repository,
    /// Loaded from `~/.config/waylode/automations.json`.
    User,
}

/// Supported local automation trigger kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationTrigger {
    CiRed {
        #[serde(default)]
        workflow: Option<String>,
        #[serde(default)]
        branch: Option<String>,
    },
    PrComment {
        #[serde(default)]
        author_allowlist: Vec<String>,
        #[serde(default)]
        mention_prefix: Option<String>,
    },
    ScheduleCron {
        expression: String,
    },
    CollisionDetected {
        #[serde(default)]
        path_prefix: Option<String>,
    },
}

/// Action executed when a rule triggers and passes all admission gates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationAction {
    /// Command argv (`argv[0]` is executable, `argv[1..]` are args; never `sh -c` implicitly).
    pub argv: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
}

/// One declarative automation rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationRule {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub trigger: AutomationTrigger,
    pub action: AutomationAction,
}

fn default_true() -> bool {
    true
}

/// File format for `.gitpulse/automations.json` and `~/.config/waylode/automations.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationsFile {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    pub rules: Vec<AutomationRule>,
}

fn default_schema_version() -> u32 {
    1
}

/// Loaded rule set paired with its scope and exact raw-bytes SHA-256 digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedRuleSet {
    pub scope: RuleScope,
    pub source_path: PathBuf,
    pub raw_sha256: String,
    pub rules: Vec<AutomationRule>,
}

/// Human approval record pinning the exact SHA-256 bytes of a repo's `.gitpulse/automations.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoAutomationApproval {
    pub repo_path: String,
    pub approved_sha256: String,
    pub approved_by: String,
    pub approved_at_ms: u64,
}

/// Incoming local event evaluated against loaded rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationEvent {
    CiRed {
        workflow: String,
        branch: String,
    },
    PrComment {
        author: String,
        body: String,
        pr_number: u64,
    },
    ScheduleTick {
        minute: u8,
        hour: u8,
        day_of_month: u8,
        month: u8,
        day_of_week: u8,
    },
    CollisionDetected {
        path: String,
        worktrees: Vec<String>,
    },
}

/// Why an automation rule was refused or deferred.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GateBlockReason {
    RepoApprovalMissing {
        expected_sha256: String,
    },
    RepoApprovalMismatch {
        approved_sha256: String,
        actual_sha256: String,
    },
    EmptyCommand,
    InvalidCron {
        expression: String,
        detail: String,
    },
    ManviCommandGateBlocked {
        detail: String,
    },
    HostLoadGovernorRefused {
        detail: String,
    },
}

/// Outcome of evaluating a matching rule against all three mandatory safety gates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AutomationDecision {
    Admitted {
        rule_id: String,
        scope: RuleScope,
        argv: Vec<String>,
    },
    Refused {
        rule_id: String,
        scope: RuleScope,
        reason: GateBlockReason,
    },
    Deferred {
        rule_id: String,
        scope: RuleScope,
        reason: GateBlockReason,
    },
}

/// Compute lowercase hex SHA-256 digest of raw bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Load a declarative automations file from disk and record its exact raw-bytes SHA-256.
pub fn load_rule_set(path: &Path, scope: RuleScope) -> Result<LoadedRuleSet, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("failed to read automations file {}: {e}", path.display()))?;
    let raw_sha256 = sha256_hex(&bytes);
    let parsed: AutomationsFile = serde_json::from_slice(&bytes)
        .map_err(|e| format!("failed to parse automations JSON {}: {e}", path.display()))?;
    for rule in &parsed.rules {
        if let AutomationTrigger::ScheduleCron { ref expression } = rule.trigger {
            validate_cron_expression(expression)?;
        }
    }
    Ok(LoadedRuleSet {
        scope,
        source_path: path.to_path_buf(),
        raw_sha256,
        rules: parsed.rules,
    })
}

/// Default repo-scoped path `<repo>/.gitpulse/automations.json`.
pub fn repo_automations_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".gitpulse").join("automations.json")
}

/// Default user-scoped path `<config_home>/waylode/automations.json`.
pub fn user_automations_path(config_home: &Path) -> PathBuf {
    config_home.join("waylode").join("automations.json")
}

/// Injectable Manvi command gate (hosts implement this over `harness::guard_command`).
pub trait CommandGate {
    fn check(&self, repo_path: &str, argv: &[&str]) -> Result<(), String>;
}

/// Injectable Host Load Governor admission check.
pub trait LoadGovernorGate {
    fn check_admission(&self) -> Result<(), String>;
}

/// Adapter bridging any [`LoadVerdictReader`] to [`LoadGovernorGate`].
pub struct VerdictLoadGovernor<R> {
    pub reader: R,
}

impl<R: LoadVerdictReader> LoadGovernorGate for VerdictLoadGovernor<R> {
    fn check_admission(&self) -> Result<(), String> {
        match self.reader.read_verdict()? {
            None => Ok(()),
            Some(verdict) => check_host_load_verdict(verdict),
        }
    }
}

/// Pure verdict admission check shared by production hosts and tests.
pub fn check_host_load_verdict(verdict: HostLoadVerdict) -> Result<(), String> {
    if !verdict.admit || verdict.shed_background || verdict.tier == HostLoadTier::Severe {
        return Err(format!(
            "host load governor deferred background automation (tier={:?}, admit={}, shed_background={})",
            verdict.tier, verdict.admit, verdict.shed_background
        ));
    }
    Ok(())
}

/// Evaluate all enabled rules in `rule_set` against `event`, enforcing all 3 mandatory gates.
pub fn evaluate_rule_set(
    repo_path: &str,
    rule_set: &LoadedRuleSet,
    event: &AutomationEvent,
    repo_approval: Option<&RepoAutomationApproval>,
    command_gate: &dyn CommandGate,
    load_gate: &dyn LoadGovernorGate,
) -> Vec<AutomationDecision> {
    let mut decisions = Vec::new();

    for rule in &rule_set.rules {
        if !rule.enabled || !trigger_matches(&rule.trigger, event) {
            continue;
        }

        // Gate 1: Mandatory byte-for-byte human approval for repository-scoped rules.
        if rule_set.scope == RuleScope::Repository {
            match repo_approval {
                None => {
                    decisions.push(AutomationDecision::Refused {
                        rule_id: rule.id.clone(),
                        scope: rule_set.scope,
                        reason: GateBlockReason::RepoApprovalMissing {
                            expected_sha256: rule_set.raw_sha256.clone(),
                        },
                    });
                    continue;
                }
                Some(approval) if approval.approved_sha256 != rule_set.raw_sha256 => {
                    decisions.push(AutomationDecision::Refused {
                        rule_id: rule.id.clone(),
                        scope: rule_set.scope,
                        reason: GateBlockReason::RepoApprovalMismatch {
                            approved_sha256: approval.approved_sha256.clone(),
                            actual_sha256: rule_set.raw_sha256.clone(),
                        },
                    });
                    continue;
                }
                Some(_) => {}
            }
        }

        if rule.action.argv.is_empty() || rule.action.argv[0].trim().is_empty() {
            decisions.push(AutomationDecision::Refused {
                rule_id: rule.id.clone(),
                scope: rule_set.scope,
                reason: GateBlockReason::EmptyCommand,
            });
            continue;
        }

        // Gate 2: Host Load Governor admission check.
        if let Err(detail) = load_gate.check_admission() {
            decisions.push(AutomationDecision::Deferred {
                rule_id: rule.id.clone(),
                scope: rule_set.scope,
                reason: GateBlockReason::HostLoadGovernorRefused { detail },
            });
            continue;
        }

        // Gate 3: Manvi Command Gate.
        let argv_refs: Vec<&str> = rule.action.argv.iter().map(String::as_str).collect();
        if let Err(detail) = command_gate.check(repo_path, &argv_refs) {
            decisions.push(AutomationDecision::Refused {
                rule_id: rule.id.clone(),
                scope: rule_set.scope,
                reason: GateBlockReason::ManviCommandGateBlocked { detail },
            });
            continue;
        }

        decisions.push(AutomationDecision::Admitted {
            rule_id: rule.id.clone(),
            scope: rule_set.scope,
            argv: rule.action.argv.clone(),
        });
    }

    decisions
}

/// Check if an event matches a rule's trigger definition.
pub fn trigger_matches(trigger: &AutomationTrigger, event: &AutomationEvent) -> bool {
    match (trigger, event) {
        (
            AutomationTrigger::CiRed { workflow, branch },
            AutomationEvent::CiRed {
                workflow: ev_wf,
                branch: ev_br,
            },
        ) => {
            let wf_ok = workflow
                .as_deref()
                .is_none_or(|w| w.is_empty() || w == "*" || w == ev_wf);
            let br_ok = branch
                .as_deref()
                .is_none_or(|b| b.is_empty() || b == "*" || b == ev_br);
            wf_ok && br_ok
        }
        (
            AutomationTrigger::PrComment {
                author_allowlist,
                mention_prefix,
            },
            AutomationEvent::PrComment { author, body, .. },
        ) => {
            let author_ok = author_allowlist.is_empty()
                || author_allowlist
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(author));
            let mention_ok = mention_prefix
                .as_deref()
                .is_none_or(|prefix| body.trim_start().starts_with(prefix));
            author_ok && mention_ok
        }
        (
            AutomationTrigger::ScheduleCron { expression },
            AutomationEvent::ScheduleTick {
                minute,
                hour,
                day_of_month,
                month,
                day_of_week,
            },
        ) => cron_matches(
            expression,
            *minute,
            *hour,
            *day_of_month,
            *month,
            *day_of_week,
        ),
        (
            AutomationTrigger::CollisionDetected { path_prefix },
            AutomationEvent::CollisionDetected { path, .. },
        ) => path_prefix
            .as_deref()
            .is_none_or(|prefix| prefix.is_empty() || path.starts_with(prefix)),
        _ => false,
    }
}

/// Validate a standard 5-field cron expression (`min hour dom month dow`).
pub fn validate_cron_expression(expr: &str) -> Result<(), String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "cron expression must have 5 fields, got {}",
            fields.len()
        ));
    }
    let ranges: [(u8, u8); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 6)];
    for (field, (min, max)) in fields.iter().zip(ranges.iter()) {
        validate_cron_field(field, *min, *max)?;
    }
    Ok(())
}

fn validate_cron_field(field: &str, min: u8, max: u8) -> Result<(), String> {
    for part in field.split(',') {
        let (base, step) = match part.split_once('/') {
            Some((b, s)) => {
                let step_num: u8 = s
                    .parse()
                    .map_err(|_| format!("invalid cron step '{s}' in '{field}'"))?;
                if step_num == 0 {
                    return Err(format!("cron step cannot be 0 in '{field}'"));
                }
                (b, Some(step_num))
            }
            None => (part, None),
        };
        if base == "*" {
            let _ = step;
            continue;
        }
        if let Some((start_s, end_s)) = base.split_once('-') {
            let start: u8 = start_s
                .parse()
                .map_err(|_| format!("invalid cron range start '{start_s}'"))?;
            let end: u8 = end_s
                .parse()
                .map_err(|_| format!("invalid cron range end '{end_s}'"))?;
            if start < min || end > max || start > end {
                return Err(format!(
                    "cron range {start}-{end} outside allowed {min}-{max}"
                ));
            }
        } else {
            let val: u8 = base
                .parse()
                .map_err(|_| format!("invalid cron value '{base}'"))?;
            if val < min || val > max {
                return Err(format!("cron value {val} outside allowed {min}-{max}"));
            }
        }
    }
    Ok(())
}

/// Evaluate whether a 5-field cron expression matches a given calendar tick.
pub fn cron_matches(
    expr: &str,
    minute: u8,
    hour: u8,
    day_of_month: u8,
    month: u8,
    day_of_week: u8,
) -> bool {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    let values = [minute, hour, day_of_month, month, day_of_week];
    let mins = [0u8, 0, 1, 1, 0];
    fields
        .iter()
        .zip(values.iter())
        .zip(mins.iter())
        .all(|((f, &v), &min)| cron_field_matches(f, v, min))
}

fn cron_field_matches(field: &str, value: u8, min: u8) -> bool {
    for part in field.split(',') {
        let (base, step) = match part.split_once('/') {
            Some((b, s)) => match s.parse::<u8>() {
                Ok(n) if n > 0 => (b, Some(n)),
                _ => return false,
            },
            None => (part, None),
        };
        let matched = if base == "*" {
            match step {
                Some(s) => value.saturating_sub(min).is_multiple_of(s),
                None => true,
            }
        } else if let Some((start_s, end_s)) = base.split_once('-') {
            match (start_s.parse::<u8>(), end_s.parse::<u8>()) {
                (Ok(start), Ok(end)) if value >= start && value <= end => match step {
                    Some(s) => (value - start).is_multiple_of(s),
                    None => true,
                },
                _ => false,
            }
        } else {
            base.parse::<u8>().ok() == Some(value)
        };
        if matched {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    struct AllowCommandGate;
    impl CommandGate for AllowCommandGate {
        fn check(&self, _repo_path: &str, _argv: &[&str]) -> Result<(), String> {
            Ok(())
        }
    }

    struct DenyCommandGate;
    impl CommandGate for DenyCommandGate {
        fn check(&self, _repo_path: &str, argv: &[&str]) -> Result<(), String> {
            Err(format!("blocked {}", argv.join(" ")))
        }
    }

    struct FixedVerdictReader(Result<Option<HostLoadVerdict>, String>);
    impl LoadVerdictReader for FixedVerdictReader {
        fn read_verdict(&self) -> Result<Option<HostLoadVerdict>, String> {
            self.0.clone()
        }
    }

    fn write_sample_repo_rules(dir: &Path, extra_space: &str) -> LoadedRuleSet {
        let path = repo_automations_path(dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let json = format!(
            r#"{{
              "version": 1,
              "rules": [
                {{
                  "id": "ci-triage",
                  "name": "Diagnose red CI",
                  "enabled": true,
                  "trigger": {{ "kind": "ci_red", "workflow": "ci", "branch": "main" }},
                  "action": {{ "argv": ["cargo", "test", "--lib"] }}
                }},
                {{
                  "id": "nightly-audit",
                  "name": "Nightly cron",
                  "enabled": true,
                  "trigger": {{ "kind": "schedule_cron", "expression": "*/15 2 * * *" }},
                  "action": {{ "argv": ["bun", "run", "design:gate"] }}
                }}
              ]
            }}{extra_space}"#
        );
        std::fs::write(&path, json).unwrap();
        load_rule_set(&path, RuleScope::Repository).unwrap()
    }

    #[test]
    fn repo_rules_require_exact_byte_for_byte_human_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let set = write_sample_repo_rules(tmp.path(), "");
        let event = AutomationEvent::CiRed {
            workflow: "ci".into(),
            branch: "main".into(),
        };
        let ok_load = VerdictLoadGovernor {
            reader: FixedVerdictReader(Ok(Some(HostLoadVerdict {
                tier: HostLoadTier::Normal,
                admit: true,
                shed_background: false,
            }))),
        };

        // Without approval -> refused
        let res = evaluate_rule_set("/repo", &set, &event, None, &AllowCommandGate, &ok_load);
        assert!(matches!(
            &res[0],
            AutomationDecision::Refused {
                reason: GateBlockReason::RepoApprovalMissing { .. },
                ..
            }
        ));

        // With exact SHA-256 approval -> admitted
        let approval = RepoAutomationApproval {
            repo_path: "/repo".into(),
            approved_sha256: set.raw_sha256.clone(),
            approved_by: "bharath".into(),
            approved_at_ms: 1_000,
        };
        let admitted = evaluate_rule_set(
            "/repo",
            &set,
            &event,
            Some(&approval),
            &AllowCommandGate,
            &ok_load,
        );
        assert!(matches!(&admitted[0], AutomationDecision::Admitted { .. }));

        // Single-byte mutation invalidates approval -> refused with mismatch
        let mutated = write_sample_repo_rules(tmp.path(), " ");
        let mismatched = evaluate_rule_set(
            "/repo",
            &mutated,
            &event,
            Some(&approval),
            &AllowCommandGate,
            &ok_load,
        );
        assert!(matches!(
            &mismatched[0],
            AutomationDecision::Refused {
                reason: GateBlockReason::RepoApprovalMismatch { .. },
                ..
            }
        ));
    }

    #[test]
    fn host_load_governor_and_manvi_gate_block_automations() {
        let tmp = tempfile::tempdir().unwrap();
        let set = write_sample_repo_rules(tmp.path(), "");
        let approval = RepoAutomationApproval {
            repo_path: "/repo".into(),
            approved_sha256: set.raw_sha256.clone(),
            approved_by: "bharath".into(),
            approved_at_ms: 1_000,
        };
        let event = AutomationEvent::CiRed {
            workflow: "ci".into(),
            branch: "main".into(),
        };

        // Host Load Governor severe verdict -> Deferred
        let severe_load = VerdictLoadGovernor {
            reader: FixedVerdictReader(Ok(Some(HostLoadVerdict {
                tier: HostLoadTier::Severe,
                admit: false,
                shed_background: true,
            }))),
        };
        let deferred = evaluate_rule_set(
            "/repo",
            &set,
            &event,
            Some(&approval),
            &AllowCommandGate,
            &severe_load,
        );
        assert!(matches!(
            &deferred[0],
            AutomationDecision::Deferred {
                reason: GateBlockReason::HostLoadGovernorRefused { .. },
                ..
            }
        ));

        // Manvi command gate blocks -> Refused
        let disabled_load = VerdictLoadGovernor {
            reader: FixedVerdictReader(Ok(None)),
        };
        let blocked = evaluate_rule_set(
            "/repo",
            &set,
            &event,
            Some(&approval),
            &DenyCommandGate,
            &disabled_load,
        );
        assert!(matches!(
            &blocked[0],
            AutomationDecision::Refused {
                reason: GateBlockReason::ManviCommandGateBlocked { .. },
                ..
            }
        ));
    }

    #[test]
    fn cron_validator_and_matcher_handle_steps_ranges_and_lists() {
        assert!(validate_cron_expression("*/15 2 * * 1-5").is_ok());
        assert!(validate_cron_expression("60 * * * *").is_err());
        assert!(validate_cron_expression("* * *").is_err());
        assert!(cron_matches("*/15 2 * * 1-5", 30, 2, 10, 11, 3));
        assert!(!cron_matches("*/15 2 * * 1-5", 14, 2, 10, 11, 3));
        assert!(!cron_matches("*/15 2 * * 1-5", 30, 2, 10, 11, 0));
    }
}
