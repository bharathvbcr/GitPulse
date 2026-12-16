//! Opt-in research prototype: deterministic behavioral loop & drift detector
//! for `waylode-hook`.
//!
//! Gated behind Cargo feature `research-loop-drift-guard` (disabled in default
//! and release builds) and runtime environment flag
//! `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`.
//!
//! Tracks three zero-LLM-call, zero-schema-migration behavioral anti-patterns
//! per session in a bounded temp-dir state file:
//!
//! 1. **Normalized command + error-signature repetition** (`>= 3` identical
//!    normalized failures; resets on changing error signature or command
//!    success).
//! 2. **File-edit content hash oscillation** (`A -> B -> A` revert cycles or
//!    `>= 4` non-converging writes to one file without an intervening passing
//!    test/build command).
//! 3. **Read-only search loops** (repeating 3-gram read/grep/glob cycles — or
//!    3x identical 1-gram/2-gram read-only cycles — without an intervening
//!    mutating edit).
//!
//! Every failure path fails open: corrupt state, I/O errors, or missing fields
//! degrade silently to no decision so valid edits are never blocked.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::advisory_once::{self, per_user_temp_dir, private_dir, PRUNE_SCAN};
use super::{decision, fnv1a, HookInput, HookOutput, PermissionDecision, PRE_TOOL_USE};
use crate::ingest::transcript::{CallResult, TokenUsage, ToolCall, USAGE_TOOL};

/// Runtime opt-in flag. Unless set to `"1"`, the detector is a complete no-op.
pub const ENV_ENABLED: &str = "WAYLODE_RESEARCH_LOOP_DRIFT_GUARD";

/// Optional mode flag: `"advisory"` (default, non-blocking `systemMessage`) or
/// `"gate"` (escalates repeated post-advisory thrashing to `PermissionDecision::Ask`
/// on `PreToolUse`).
pub const ENV_MODE: &str = "WAYLODE_RESEARCH_LOOP_DRIFT_GUARD_MODE";

/// Optional state directory override for offline replay harnesses and tests.
pub const ENV_STATE_DIR: &str = "WAYLODE_RESEARCH_LOOP_DRIFT_GUARD_DIR";

/// Identical normalized `(command, error_signature)` failures required to fire.
pub const COMMAND_FAILURE_THRESHOLD: usize = 3;

/// Non-converging writes to a single file without an intervening passing
/// test/build command required to fire.
pub const EDIT_NON_CONVERGING_THRESHOLD: usize = 4;

/// N-gram length for read-only search cycle detection (TraceProbe / Confident
/// and Wrong).
pub const SEARCH_NGRAM_LEN: usize = 3;

/// Repeat count for 1-gram / 2-gram read-only search cycles without an edit.
pub const SEARCH_SHORT_REPEAT_THRESHOLD: usize = 3;

/// Post-advisory repeats of the same pattern signature before opt-in gate mode
/// escalates (in default advisory mode this only logs).
pub const POST_ADVISORY_ESCALATION_THRESHOLD: usize = 2;

/// Maximum per-session state file size accepted on read (fail-open reset above).
const MAX_STATE_BYTES: usize = 64 * 1024;

/// Maximum file size read from disk when hashing edited file contents.
const MAX_HASHED_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum tracked files per session.
const MAX_TRACKED_FILES: usize = 16;

/// Maximum recent content hashes retained per file.
const MAX_FILE_HASH_HISTORY: usize = 8;

/// Maximum consecutive read-only search tokens retained since last edit.
const MAX_SEARCH_WINDOW: usize = 24;

/// Maximum distinct normalized command failure entries retained.
const MAX_COMMAND_ENTRIES: usize = 16;

/// Maximum pattern signatures remembered as already advised.
const MAX_ADVISED_PATTERNS: usize = 32;

/// Maximum recent `(event, tool_use_id)` keys retained to avoid double-counting
/// when multiple hook subcommands fire for the same event.
const MAX_RECENT_EVENTS: usize = 24;

/// Maximum recent `tool_use_id` values retained for edit calls so `PreToolUse`
/// and `PostToolUse` for one edit do not double-increment write counts.
const MAX_RECENT_EDIT_IDS: usize = 24;

/// TTL for pruning stale per-session state files.
const STATE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// Maximum sanitized session-id filename length.
const MAX_SESSION_ID_LEN: usize = 96;

/// Operating mode of the research loop detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuardMode {
    /// Emit one deduplicated non-blocking `systemMessage` advisory per pattern;
    /// log only on post-advisory thrashing.
    #[default]
    Advisory,
    /// Emit advisory on first detection; escalate to `PermissionDecision::Ask`
    /// on `PreToolUse` if the exact same pattern persists post-advisory.
    Gate,
}

impl GuardMode {
    pub fn from_env() -> Self {
        match std::env::var(ENV_MODE).ok().as_deref().map(str::trim) {
            Some("gate") => GuardMode::Gate,
            _ => GuardMode::Advisory,
        }
    }
}

/// Returns `true` iff `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD=1`.
pub fn is_enabled() -> bool {
    std::env::var(ENV_ENABLED)
        .ok()
        .is_some_and(|v| v.trim() == "1")
}

/// Default per-user temporary directory for per-session loop-guard state files.
pub fn default_state_dir() -> PathBuf {
    if let Ok(custom) = std::env::var(ENV_STATE_DIR) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    per_user_temp_dir("waylode-research-loop-guard")
}

/// Which deterministic behavioral anti-pattern fired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopPatternKind {
    CommandFailureLoop,
    EditHashOscillation,
    EditNonConvergingThrash,
    ReadOnlySearchLoop,
}

/// A single detection emitted by [`SessionLoopState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopDetection {
    pub kind: LoopPatternKind,
    /// Stable signature identifying this specific loop instance (for
    /// post-advisory repeat tracking).
    pub pattern_key: String,
    /// Concise, Wink-inspired non-blocking course-correction message.
    pub advisory_message: String,
    /// Number of times this exact `pattern_key` has been detected in this
    /// session (`1` = first detection).
    pub occurrences: usize,
}

/// Outcome of observing one hook event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardAction {
    /// No loop detected, or already advised in advisory-only mode.
    Silent,
    /// First detection: emit non-blocking `systemMessage` advisory.
    Advise(LoopDetection),
    /// Repeated post-advisory thrashing in explicit `GuardMode::Gate`: ask user
    /// on `PreToolUse` (still fail-open on errors).
    EscalateGate(LoopDetection),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct CommandFailureEntry {
    norm_cmd: String,
    last_error_sig: String,
    consecutive_same_error: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct FileEditEntry {
    path: String,
    /// Bounded recent content/diff hashes (oldest first, newest last).
    hashes: Vec<String>,
    /// Writes to this file since the last passing test/build command.
    writes_since_test_pass: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct AdvisedPatternEntry {
    pattern_key: String,
    count: usize,
}

/// Bounded per-session state persisted across `waylode-hook` invocations.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLoopState {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    updated_unix_secs: u64,
    #[serde(default)]
    command_failures: Vec<CommandFailureEntry>,
    #[serde(default)]
    file_edits: Vec<FileEditEntry>,
    #[serde(default)]
    search_window: Vec<String>,
    #[serde(default)]
    advised_patterns: Vec<AdvisedPatternEntry>,
    #[serde(default)]
    recent_event_keys: Vec<String>,
    #[serde(default)]
    recent_edit_ids: Vec<String>,
}

const STATE_SCHEMA_VERSION: u32 = 1;

impl SessionLoopState {
    pub fn new() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            updated_unix_secs: now_unix_secs(),
            ..Default::default()
        }
    }

    /// Loads per-session state from `dir`, failing open to fresh state on any
    /// I/O, size, or JSON parse error.
    pub fn load_or_fresh(dir: &Path, session_id: &str) -> Self {
        let Some(path) = state_file_path(dir, session_id) else {
            return Self::new();
        };
        let Ok(meta) = fs::metadata(&path) else {
            return Self::new();
        };
        if !meta.is_file() || meta.len() as usize > MAX_STATE_BYTES {
            return Self::new();
        }
        let Ok(bytes) = fs::read(&path) else {
            return Self::new();
        };
        match serde_json::from_slice::<SessionLoopState>(&bytes) {
            Ok(mut state) if state.schema_version == STATE_SCHEMA_VERSION => {
                state.enforce_bounds();
                state
            }
            _ => Self::new(),
        }
    }

    /// Atomically persists per-session state to `dir`, swallowing any I/O error
    /// so hook execution always fails open.
    pub fn save_best_effort(&mut self, dir: &Path, session_id: &str) {
        let Some(path) = state_file_path(dir, session_id) else {
            return;
        };
        if private_dir(dir).is_err() {
            return;
        }
        self.schema_version = STATE_SCHEMA_VERSION;
        self.updated_unix_secs = now_unix_secs();
        self.enforce_bounds();
        let Ok(bytes) = serde_json::to_vec(self) else {
            return;
        };
        if bytes.len() > MAX_STATE_BYTES {
            return;
        }
        let tmp_name = format!(
            ".tmp-{}-{:016x}",
            std::process::id(),
            fnv1a(&format!("{session_id}-{}", self.updated_unix_secs))
        );
        let tmp_path = dir.join(tmp_name);
        if let Ok(mut f) = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
        {
            if f.write_all(&bytes).is_ok() {
                let _ = fs::rename(&tmp_path, &path);
            } else {
                let _ = fs::remove_file(&tmp_path);
            }
        }
        prune_stale_state_files(dir, SystemTime::now());
    }

    fn enforce_bounds(&mut self) {
        trim_front(&mut self.command_failures, MAX_COMMAND_ENTRIES);
        trim_front(&mut self.file_edits, MAX_TRACKED_FILES);
        for f in &mut self.file_edits {
            trim_front(&mut f.hashes, MAX_FILE_HASH_HISTORY);
        }
        trim_front(&mut self.search_window, MAX_SEARCH_WINDOW);
        trim_front(&mut self.advised_patterns, MAX_ADVISED_PATTERNS);
        trim_front(&mut self.recent_event_keys, MAX_RECENT_EVENTS);
        trim_front(&mut self.recent_edit_ids, MAX_RECENT_EDIT_IDS);
    }

    /// Feeds one live or replayed [`HookInput`] into the state machine and
    /// returns the graduated [`GuardAction`].
    pub fn observe_hook(&mut self, input: &HookInput, mode: GuardMode) -> GuardAction {
        let event = canonical_event_name(&input.hook_event_name);
        if event.is_empty() {
            return GuardAction::Silent;
        }

        // Prevent double-counting when two subcommands (e.g. `notify` and
        // `peer-inbox`) fire on the same PostToolUse `tool_use_id`.
        if !input.tool_use_id.is_empty() {
            let ev_key = format!("{event}:{}", input.tool_use_id);
            if self.recent_event_keys.iter().any(|k| k == &ev_key) {
                return GuardAction::Silent;
            }
            self.recent_event_keys.push(ev_key);
            trim_front(&mut self.recent_event_keys, MAX_RECENT_EVENTS);
        }

        let tool = input.tool_name.trim();
        if tool.is_empty() {
            return GuardAction::Silent;
        }

        let is_pre = event == "PreToolUse";
        let is_post = event == "PostToolUse";
        let is_failure = event == "PostToolUseFailure";

        if is_command_tool(tool) {
            let norm_cmd = normalize_command(&input.command);
            if norm_cmd.is_empty() {
                return GuardAction::Silent;
            }

            // Read-only shell commands (e.g. `rg`, `grep`, `cat`, `git status`)
            // participate in read-only search loop tracking on PreToolUse / PostToolUse.
            if is_read_only_command(&norm_cmd) {
                if is_post || (is_pre && !input.tool_use_id.is_empty()) {
                    // Only track on PostToolUse (or PreToolUse when PostToolUse hasn't run).
                    if is_post {
                        let token = format!("sh:{norm_cmd}");
                        return self.record_search_token(token, is_pre, mode);
                    }
                }
                return GuardAction::Silent;
            }

            if is_failure || (is_post && hook_indicates_command_failure(input)) {
                let err_text = extract_error_text(input);
                let err_sig = normalize_error_signature(&err_text);
                return self.record_command_failure(&norm_cmd, &err_sig, is_pre, mode);
            }

            if is_post {
                // Command succeeded: reset failure counter for this command.
                self.record_command_success(&norm_cmd);
                if is_test_or_build_command(&norm_cmd) {
                    self.reset_writes_since_test_pass();
                }
                return GuardAction::Silent;
            }

            // On PreToolUse in explicit gate mode, check if this command is
            // already in a post-advisory thrashing loop.
            if is_pre && mode == GuardMode::Gate {
                if let Some(action) = self.check_pre_command_gate(&norm_cmd) {
                    return action;
                }
            }
            return GuardAction::Silent;
        }

        if is_edit_tool(tool) {
            let path = normalize_file_path(&input.file_path, &input.cwd);
            if path.is_empty() {
                return GuardAction::Silent;
            }
            // Any file edit breaks a read-only search loop.
            self.search_window.clear();

            if is_failure {
                return GuardAction::Silent;
            }

            // Avoid double-counting PreToolUse + PostToolUse for the same edit call.
            let already_counted_edit = !input.tool_use_id.is_empty()
                && self
                    .recent_edit_ids
                    .iter()
                    .any(|id| id == &input.tool_use_id);

            let content_hash = compute_edit_hash(input, is_post);
            if already_counted_edit {
                // Update the latest hash with the post-write on-disk hash if
                // available, without incrementing write count again.
                if is_post {
                    if let Some(entry) = self.file_edits.iter_mut().find(|e| e.path == path) {
                        if let Some(last) = entry.hashes.last_mut() {
                            *last = content_hash;
                        }
                    }
                }
                return GuardAction::Silent;
            }

            if !input.tool_use_id.is_empty() {
                self.recent_edit_ids.push(input.tool_use_id.clone());
                trim_front(&mut self.recent_edit_ids, MAX_RECENT_EDIT_IDS);
            }

            return self.record_file_edit(&path, content_hash, is_pre, mode);
        }

        if is_read_only_tool(tool) {
            // Track read-only search calls on PostToolUse (or PreToolUse if a
            // host/replay feeds only PreToolUse).
            if is_post || is_pre {
                let token = normalize_read_only_call(input);
                if !token.is_empty() {
                    return self.record_search_token(token, is_pre, mode);
                }
            }
        }

        GuardAction::Silent
    }

    /// Directly records a command failure (also used by transcript replay).
    pub fn record_command_failure(
        &mut self,
        norm_cmd: &str,
        error_sig: &str,
        is_pre_tool_use: bool,
        mode: GuardMode,
    ) -> GuardAction {
        let count = if let Some(entry) = self
            .command_failures
            .iter_mut()
            .find(|e| e.norm_cmd == norm_cmd)
        {
            if entry.last_error_sig == error_sig {
                entry.consecutive_same_error = entry.consecutive_same_error.saturating_add(1);
            } else {
                // Changing error signature indicates debugging progress — reset!
                entry.last_error_sig = error_sig.to_string();
                entry.consecutive_same_error = 1;
            }
            entry.consecutive_same_error
        } else {
            self.command_failures.push(CommandFailureEntry {
                norm_cmd: norm_cmd.to_string(),
                last_error_sig: error_sig.to_string(),
                consecutive_same_error: 1,
            });
            trim_front(&mut self.command_failures, MAX_COMMAND_ENTRIES);
            1
        };

        if count >= COMMAND_FAILURE_THRESHOLD {
            let pattern_key = format!("cmd:{:016x}:{error_sig}", fnv1a(norm_cmd));
            let short_cmd = truncate_for_message(norm_cmd, 72);
            let msg = format!(
                "[Waylode Loop Guard] Repeated command failure ({count}x identical error signature) \
                 for `{short_cmd}`. Stop re-running the same failing command; inspect the root cause, \
                 read the failing symbol/test, or try a different approach."
            );
            return self.emit_or_escalate(
                LoopPatternKind::CommandFailureLoop,
                pattern_key,
                msg,
                is_pre_tool_use,
                mode,
            );
        }
        GuardAction::Silent
    }

    /// Resets failure streak for `norm_cmd` on success.
    pub fn record_command_success(&mut self, norm_cmd: &str) {
        self.command_failures.retain(|e| e.norm_cmd != norm_cmd);
    }

    /// Resets per-file `writes_since_test_pass` after a passing test/build run.
    pub fn reset_writes_since_test_pass(&mut self) {
        for entry in &mut self.file_edits {
            entry.writes_since_test_pass = 0;
        }
    }

    /// Directly records a file edit content/diff hash (also used by transcript replay).
    pub fn record_file_edit(
        &mut self,
        path: &str,
        content_hash: String,
        is_pre_tool_use: bool,
        mode: GuardMode,
    ) -> GuardAction {
        self.search_window.clear();

        let (oscillation, writes_without_pass) =
            if let Some(entry) = self.file_edits.iter_mut().find(|e| e.path == path) {
                let osc = entry.hashes.len() >= 2
                    && entry.hashes[entry.hashes.len() - 2] == content_hash
                    && entry.hashes[entry.hashes.len() - 1] != content_hash;
                entry.hashes.push(content_hash);
                trim_front(&mut entry.hashes, MAX_FILE_HASH_HISTORY);
                entry.writes_since_test_pass = entry.writes_since_test_pass.saturating_add(1);
                (osc, entry.writes_since_test_pass)
            } else {
                self.file_edits.push(FileEditEntry {
                    path: path.to_string(),
                    hashes: vec![content_hash],
                    writes_since_test_pass: 1,
                });
                trim_front(&mut self.file_edits, MAX_TRACKED_FILES);
                (false, 1)
            };

        let short_path = truncate_for_message(path, 72);
        if oscillation {
            let pattern_key = format!("edit-aba:{:016x}", fnv1a(path));
            let msg = format!(
                "[Waylode Loop Guard] File-edit oscillation (A-B-A revert cycle) detected on \
                 `{short_path}`. Pause editing this file, review the diff and failing assertion, \
                 and formulate a new fix hypothesis instead of toggling prior edits."
            );
            return self.emit_or_escalate(
                LoopPatternKind::EditHashOscillation,
                pattern_key,
                msg,
                is_pre_tool_use,
                mode,
            );
        }

        if writes_without_pass >= EDIT_NON_CONVERGING_THRESHOLD {
            let pattern_key = format!("edit-thrash:{:016x}", fnv1a(path));
            let msg = format!(
                "[Waylode Loop Guard] {writes_without_pass} consecutive edits to `{short_path}` \
                 without a passing test/build run. Run targeted verification or step back to \
                 re-check assumptions before rewriting this file again."
            );
            return self.emit_or_escalate(
                LoopPatternKind::EditNonConvergingThrash,
                pattern_key,
                msg,
                is_pre_tool_use,
                mode,
            );
        }

        GuardAction::Silent
    }

    /// Directly records a read-only search/read call token.
    pub fn record_search_token(
        &mut self,
        token: String,
        is_pre_tool_use: bool,
        mode: GuardMode,
    ) -> GuardAction {
        self.search_window.push(token);
        trim_front(&mut self.search_window, MAX_SEARCH_WINDOW);

        if let Some((cycle_desc, cycle_sig)) = detect_search_cycle(&self.search_window) {
            let pattern_key = format!("search:{cycle_sig}");
            let msg = format!(
                "[Waylode Loop Guard] Read-only search loop detected ({cycle_desc}) with no \
                 intervening edit. Synthesize what you already found, narrow the hypothesis, \
                 or make a concrete edit/test step instead of repeating the same queries."
            );
            return self.emit_or_escalate(
                LoopPatternKind::ReadOnlySearchLoop,
                pattern_key,
                msg,
                is_pre_tool_use,
                mode,
            );
        }
        GuardAction::Silent
    }

    fn check_pre_command_gate(&self, norm_cmd: &str) -> Option<GuardAction> {
        let entry = self.command_failures.iter().find(|e| {
            e.norm_cmd == norm_cmd && e.consecutive_same_error >= COMMAND_FAILURE_THRESHOLD
        })?;
        let pattern_key = format!("cmd:{:016x}:{}", fnv1a(norm_cmd), entry.last_error_sig);
        let advised = self
            .advised_patterns
            .iter()
            .find(|p| p.pattern_key == pattern_key)?;
        if advised.count >= POST_ADVISORY_ESCALATION_THRESHOLD {
            let short_cmd = truncate_for_message(norm_cmd, 72);
            return Some(GuardAction::EscalateGate(LoopDetection {
                kind: LoopPatternKind::CommandFailureLoop,
                pattern_key,
                advisory_message: format!(
                    "[Waylode Loop Guard] Repeated post-advisory command failure ({}x) for `{short_cmd}`. \
                     Confirm before running the same failing command again.",
                    entry.consecutive_same_error
                ),
                occurrences: advised.count,
            }));
        }
        None
    }

    fn emit_or_escalate(
        &mut self,
        kind: LoopPatternKind,
        pattern_key: String,
        advisory_message: String,
        is_pre_tool_use: bool,
        mode: GuardMode,
    ) -> GuardAction {
        let occurrences = if let Some(entry) = self
            .advised_patterns
            .iter_mut()
            .find(|p| p.pattern_key == pattern_key)
        {
            entry.count = entry.count.saturating_add(1);
            entry.count
        } else {
            self.advised_patterns.push(AdvisedPatternEntry {
                pattern_key: pattern_key.clone(),
                count: 1,
            });
            trim_front(&mut self.advised_patterns, MAX_ADVISED_PATTERNS);
            1
        };

        let detection = LoopDetection {
            kind,
            pattern_key,
            advisory_message,
            occurrences,
        };

        if occurrences == 1 {
            return GuardAction::Advise(detection);
        }

        if occurrences >= POST_ADVISORY_ESCALATION_THRESHOLD {
            if mode == GuardMode::Gate && is_pre_tool_use {
                return GuardAction::EscalateGate(detection);
            }
            log::info!(
                target: "hook",
                "loop_drift_guard: post-advisory thrashing ({}x) for pattern {}",
                detection.occurrences,
                detection.pattern_key
            );
        }

        GuardAction::Silent
    }
}

/// Top-level hook integration called by [`super::dispatch`] when compiled with
/// `--features research-loop-drift-guard`.
///
/// Complete no-op when `WAYLODE_RESEARCH_LOOP_DRIFT_GUARD != "1"`. Fails open
/// on any panic or I/O error.
pub fn observe_and_attach(subcommand: &str, input: &HookInput, output: HookOutput) -> HookOutput {
    if !is_enabled() {
        return output;
    }
    let state_dir = default_state_dir();
    let dedupe_dir = advisory_once::marker_dir();
    let mode = GuardMode::from_env();
    observe_and_attach_in(&state_dir, &dedupe_dir, subcommand, input, output, mode)
}

/// Testable version of [`observe_and_attach`] with explicit state and dedupe
/// directories.
pub fn observe_and_attach_in(
    state_dir: &Path,
    dedupe_dir: &Path,
    subcommand: &str,
    input: &HookInput,
    output: HookOutput,
    mode: GuardMode,
) -> HookOutput {
    let session_id = if input.session_id.trim().is_empty() {
        "default-session"
    } else {
        input.session_id.trim()
    };

    let mut state = SessionLoopState::load_or_fresh(state_dir, session_id);
    let action = state.observe_hook(input, mode);
    state.save_best_effort(state_dir, session_id);

    apply_action_to_output(action, dedupe_dir, subcommand, input, output)
}

/// Observes a hook event when the primary subcommand returned a non-blocking
/// error (for example `notify` on headless Linux where no desktop socket
/// exists), returning `Some(HookOutput)` only when an advisory was produced.
pub fn observe_on_silent_error(subcommand: &str, input: &HookInput) -> Option<HookOutput> {
    if !is_enabled() {
        return None;
    }
    let out = observe_and_attach(subcommand, input, HookOutput::silent());
    if out.is_silent() {
        None
    } else {
        Some(out)
    }
}

fn apply_action_to_output(
    action: GuardAction,
    dedupe_dir: &Path,
    subcommand: &str,
    input: &HookInput,
    mut output: HookOutput,
) -> HookOutput {
    match action {
        GuardAction::Silent => output,
        GuardAction::Advise(det) => {
            let candidate = HookOutput::notice(det.advisory_message);
            let deduped = advisory_once::dedupe_in(
                dedupe_dir,
                &format!("loop-drift-{subcommand}"),
                input,
                candidate,
            );
            if let Some(msg) = deduped.system_message {
                output.system_message = match output.system_message {
                    Some(existing) if !existing.trim().is_empty() => {
                        Some(format!("{existing}\n{msg}"))
                    }
                    _ => Some(msg),
                };
            }
            output
        }
        GuardAction::EscalateGate(det) => {
            // Never override an existing Deny/Ask decision from collision-guard
            // or command-gate.
            if output.hook_specific_output.is_none() {
                output.hook_specific_output = Some(decision(
                    PRE_TOOL_USE,
                    PermissionDecision::Ask,
                    det.advisory_message.clone(),
                ));
            }
            output.system_message = match output.system_message {
                Some(existing) if !existing.trim().is_empty() => {
                    Some(format!("{existing}\n{}", det.advisory_message))
                }
                _ => Some(det.advisory_message),
            };
            output
        }
    }
}

/* ── Offline Transcript Replay Adapter ───────────────────────────────────── */

/// Result of replaying a transcript's [`ToolCall`] sequence through
/// [`SessionLoopState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptReplaySummary {
    pub total_calls: usize,
    pub total_tokens: u64,
    pub first_detection_step: Option<usize>,
    pub first_detection_tokens: Option<u64>,
    pub tokens_after_first_detection: u64,
    pub detections: Vec<(usize, LoopPatternKind, String)>,
}

/// Replays parsed [`crate::ingest::transcript::ToolCall`] records (`session.edit`,
/// `session.command`, `session.usage`) through [`SessionLoopState`].
pub fn replay_transcript_calls(calls: &[ToolCall]) -> TranscriptReplaySummary {
    let mut state = SessionLoopState::new();
    let mut summary = TranscriptReplaySummary::default();

    for (idx, call) in calls.iter().enumerate() {
        if call.tool == USAGE_TOOL {
            if let Some(TokenUsage {
                input,
                output,
                cache_read,
                cache_creation,
            }) = call.usage
            {
                let step_tokens = input
                    .saturating_add(output)
                    .saturating_add(cache_read)
                    .saturating_add(cache_creation);
                summary.total_tokens = summary.total_tokens.saturating_add(step_tokens);
                if summary.first_detection_step.is_some() {
                    summary.tokens_after_first_detection = summary
                        .tokens_after_first_detection
                        .saturating_add(step_tokens);
                }
            }
            continue;
        }

        summary.total_calls += 1;
        let action = match call.action() {
            "session.command" => {
                let norm_cmd = normalize_command(call.command.as_deref().unwrap_or_default());
                if norm_cmd.is_empty() {
                    GuardAction::Silent
                } else if is_read_only_command(&norm_cmd) {
                    state.record_search_token(format!("sh:{norm_cmd}"), false, GuardMode::Advisory)
                } else {
                    match call.result {
                        CallResult::Errored => {
                            // Transcript rows do not retain stderr prose; key
                            // on the normalized command's error bucket.
                            let sig = format!("{:016x}", fnv1a(&format!("err:{norm_cmd}")));
                            state.record_command_failure(
                                &norm_cmd,
                                &sig,
                                false,
                                GuardMode::Advisory,
                            )
                        }
                        CallResult::Succeeded => {
                            state.record_command_success(&norm_cmd);
                            if is_test_or_build_command(&norm_cmd) {
                                state.reset_writes_since_test_pass();
                            }
                            GuardAction::Silent
                        }
                        CallResult::Unobserved => GuardAction::Silent,
                    }
                }
            }
            "session.edit" => {
                let path =
                    normalize_file_path(call.file_path.as_deref().unwrap_or_default(), &call.cwd);
                if path.is_empty() || call.result == CallResult::Errored {
                    GuardAction::Silent
                } else {
                    let hash = format!(
                        "{:016x}",
                        fnv1a(&format!("{}:{}:{idx}", call.tool, call.object()))
                    );
                    state.record_file_edit(&path, hash, false, GuardMode::Advisory)
                }
            }
            _ => GuardAction::Silent,
        };

        if let GuardAction::Advise(det) | GuardAction::EscalateGate(det) = action {
            if summary.first_detection_step.is_none() {
                summary.first_detection_step = Some(summary.total_calls);
                summary.first_detection_tokens = Some(summary.total_tokens);
            }
            summary
                .detections
                .push((summary.total_calls, det.kind, det.pattern_key));
        }
    }

    summary
}

/* ── Deterministic Normalizers & Helpers ─────────────────────────────────── */

fn canonical_event_name(raw: &str) -> &'static str {
    match raw.trim() {
        "PreToolUse" | "preToolUse" => "PreToolUse",
        "PostToolUse" | "postToolUse" => "PostToolUse",
        "PostToolUseFailure" | "postToolUseFailure" => "PostToolUseFailure",
        _ => "",
    }
}

fn is_command_tool(tool: &str) -> bool {
    matches!(
        tool,
        "Bash" | "bash" | "shell" | "run_command" | "RunCommand" | "execute_command"
    )
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(
        tool,
        "Edit"
            | "MultiEdit"
            | "Write"
            | "NotebookEdit"
            | "edit_file"
            | "multi_edit"
            | "write_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "notebook_edit"
    )
}

fn is_read_only_tool(tool: &str) -> bool {
    matches!(
        tool,
        "Read"
            | "Grep"
            | "Glob"
            | "Find"
            | "Search"
            | "LS"
            | "ListDir"
            | "view_file"
            | "read_file"
            | "grep_search"
            | "find_by_name"
            | "list_dir"
            | "codebase_search"
    )
}

/// Normalizes a shell command by stripping leading `cd <dir> &&`, trailing
/// output-slicing pipes (`2>&1`, `| tail`, `| head`, `| tee`), collapsing
/// whitespace, and scrubbing transient hex/temp tokens.
pub fn normalize_command(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return String::new();
    }
    // Strip leading `cd <dir> && ` or `cd <dir> ; ` prefixes.
    loop {
        let trimmed = s.trim_start();
        if let Some(rest) = trimmed.strip_prefix("cd ") {
            if let Some(pos) = rest.find("&&") {
                s = rest[pos + 2..].trim_start().to_string();
                continue;
            }
            if let Some(pos) = rest.find(';') {
                s = rest[pos + 1..].trim_start().to_string();
                continue;
            }
        }
        break;
    }

    // Strip trailing `2>&1` and output-slicing pipes like `| tail -n 50` or `| head -n 40`.
    if let Some((left, right)) = s.rsplit_once('|') {
        let r = right.trim_start();
        if r.starts_with("tail")
            || r.starts_with("head")
            || r.starts_with("tee ")
            || r.starts_with("cat")
            || r.starts_with("sed ")
        {
            s = left.trim_end().to_string();
        }
    }
    s = s.replace("2>&1", " ");

    // Collapse whitespace and scrub volatile tokens.
    let tokens: Vec<String> = s.split_whitespace().map(scrub_volatile_token).collect();
    tokens.join(" ").to_ascii_lowercase()
}

fn scrub_volatile_token(tok: &str) -> String {
    if tok.starts_with("/tmp/") || tok.starts_with("/var/folders/") {
        return "<TMP>".to_string();
    }
    if let Some((prefix, val)) = tok.split_once('=') {
        if val.starts_with("/tmp/") || val.starts_with("/var/folders/") {
            return format!("{prefix}=<TMP>");
        }
    }
    if tok.starts_with("0x") && tok.len() >= 6 && tok[2..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return "<HEX>".to_string();
    }
    tok.to_string()
}

/// Normalizes an error / stderr payload into a stable 16-hex-char signature.
///
/// Strips ANSI escape codes, line/column numbers, durations, hex addresses,
/// and numeric timestamps so identical logical failures hash identically while
/// genuinely different compiler/test errors produce distinct signatures.
pub fn normalize_error_signature(raw: &str) -> String {
    let stripped = strip_ansi(raw);
    let mut informative: Vec<String> = Vec::new();
    let mut fallback: Vec<String> = Vec::new();

    for line in stripped.lines() {
        let cleaned = normalize_error_line(line);
        if cleaned.is_empty() {
            continue;
        }
        if is_informative_error_line(&cleaned) {
            informative.push(cleaned);
            if informative.len() >= 3 {
                break;
            }
        } else if fallback.len() < 3 {
            fallback.push(cleaned);
        }
    }

    let chosen = if informative.is_empty() {
        fallback
    } else {
        informative
    };
    let canonical = if chosen.is_empty() {
        "generic_error".to_string()
    } else {
        chosen.join("\n")
    };
    format!("{:016x}", fnv1a(&canonical))
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn normalize_error_line(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    for tok in trimmed.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if lower.starts_with("0x")
            && lower.len() >= 6
            && lower[2..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            out.push("<hex>".to_string());
            continue;
        }
        // Durations like `0.42s`, `123ms`, `4.5us`.
        if is_duration_token(&lower) {
            out.push("<dur>".to_string());
            continue;
        }
        // Pure multi-digit numbers (timestamps, PIDs, line numbers).
        if lower.len() >= 3 && lower.bytes().all(|b| b.is_ascii_digit()) {
            out.push("<num>".to_string());
            continue;
        }
        // Strip `:line:col` suffixes from file paths (`src/foo.rs:42:10:` -> `src/foo.rs`).
        out.push(strip_line_col(&lower));
    }
    out.join(" ")
}

fn is_duration_token(tok: &str) -> bool {
    let trimmed = tok
        .trim_start_matches(['(', '['])
        .trim_end_matches([',', ';', ':', ')', ']']);
    for suffix in ["ms", "us", "ns", "s"] {
        if let Some(num) = trimmed.strip_suffix(suffix) {
            if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return true;
            }
        }
    }
    false
}

fn strip_line_col(tok: &str) -> String {
    let parts: Vec<&str> = tok.split(':').collect();
    if parts.len() >= 2 && parts[1].bytes().all(|b| b.is_ascii_digit()) && !parts[1].is_empty() {
        return parts[0].to_string();
    }
    tok.to_string()
}

fn is_informative_error_line(lower: &str) -> bool {
    [
        "error",
        "failed",
        "failure",
        "panic",
        "assertion",
        "exception",
        "traceback",
        "cannot",
        "undefined",
        "mismatch",
        "expected",
        "unresolved",
        "not found",
        "exit code",
        "exited with",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn hook_indicates_command_failure(input: &HookInput) -> bool {
    if !input.error.trim().is_empty() || !input.error_details.trim().is_empty() {
        return true;
    }
    if let Some(resp) = &input.raw_tool_response {
        if resp.get("is_error").and_then(Value::as_bool) == Some(true)
            || resp.get("isError").and_then(Value::as_bool) == Some(true)
        {
            return true;
        }
        if let Some(code) = resp
            .get("exit_code")
            .or_else(|| resp.get("exitCode"))
            .and_then(Value::as_i64)
        {
            if code != 0 {
                return true;
            }
        }
    }
    false
}

fn extract_error_text(input: &HookInput) -> String {
    let mut parts = Vec::new();
    if !input.error.trim().is_empty() {
        parts.push(input.error.trim().to_string());
    }
    if !input.error_details.trim().is_empty() {
        parts.push(input.error_details.trim().to_string());
    }
    if let Some(resp) = &input.raw_tool_response {
        match resp {
            Value::String(s) if !s.trim().is_empty() => parts.push(s.trim().to_string()),
            Value::Object(map) => {
                for key in ["stderr", "error", "message", "output", "stdout"] {
                    if let Some(s) = map.get(key).and_then(Value::as_str) {
                        if !s.trim().is_empty() {
                            parts.push(s.trim().to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    parts.join("\n")
}

/// Returns `true` when `norm_cmd` is a test or build verification command whose
/// clean exit represents real verification progress.
pub fn is_test_or_build_command(norm_cmd: &str) -> bool {
    let prefixes = [
        "cargo test",
        "cargo nextest",
        "cargo check",
        "cargo build",
        "cargo clippy",
        "pytest",
        "python -m pytest",
        "python3 -m pytest",
        "python -m unittest",
        "python3 -m unittest",
        "go test",
        "go build",
        "npm test",
        "npm run test",
        "npm run build",
        "bun test",
        "bun run test",
        "bun run check",
        "vitest",
        "npx vitest",
        "jest",
        "npx jest",
        "make test",
        "make check",
        "ctest",
    ];
    prefixes.iter().any(|p| norm_cmd.starts_with(p))
}

/// Returns `true` when `norm_cmd` is a pure read-only inspection/search command.
pub fn is_read_only_command(norm_cmd: &str) -> bool {
    let prefixes = [
        "rg ",
        "grep ",
        "egrep ",
        "fgrep ",
        "ag ",
        "ack ",
        "find ",
        "fd ",
        "ls",
        "cat ",
        "head ",
        "tail ",
        "wc ",
        "tree",
        "stat ",
        "file ",
        "git status",
        "git diff",
        "git log",
        "git show",
        "git grep",
    ];
    prefixes
        .iter()
        .any(|p| norm_cmd == p.trim() || norm_cmd.starts_with(p))
}

fn normalize_file_path(file_path: &str, cwd: &str) -> String {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        if !cwd.trim().is_empty() {
            if let Ok(rel) = p.strip_prefix(Path::new(cwd.trim())) {
                return rel.to_string_lossy().replace('\\', "/");
            }
        }
        return trimmed.replace('\\', "/");
    }
    trimmed.replace('\\', "/")
}

fn compute_edit_hash(input: &HookInput, prefer_disk: bool) -> String {
    // When PostToolUse fires and the file exists on disk, hash its actual bytes
    // so A-B-A reverts are detected with 100% fidelity regardless of edit tool.
    if prefer_disk && !input.file_path.trim().is_empty() {
        let candidate = if Path::new(&input.file_path).is_absolute() {
            PathBuf::from(&input.file_path)
        } else if !input.cwd.trim().is_empty() {
            Path::new(&input.cwd).join(&input.file_path)
        } else {
            PathBuf::from(&input.file_path)
        };
        if let Ok(meta) = fs::metadata(&candidate) {
            if meta.is_file() && meta.len() <= MAX_HASHED_FILE_BYTES {
                if let Ok(bytes) = fs::read(&candidate) {
                    let digest = Sha256::digest(&bytes);
                    return hex_prefix_16(&digest);
                }
            }
        }
    }

    // Fallback (PreToolUse or offline replay where file is not on disk): hash
    // the new content / replacement string from `raw_tool_input`.
    if let Some(raw) = &input.raw_tool_input {
        for key in [
            "content",
            "new_string",
            "ReplacementContent",
            "CodeContent",
            "new_source",
        ] {
            if let Some(s) = raw.get(key).and_then(Value::as_str) {
                let digest = Sha256::digest(s.as_bytes());
                return hex_prefix_16(&digest);
            }
        }
        if let Ok(serialized) = serde_json::to_vec(raw) {
            let digest = Sha256::digest(&serialized);
            return hex_prefix_16(&digest);
        }
    }

    format!("{:016x}", fnv1a(&input.tool_summary))
}

fn hex_prefix_16(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(16);
    for b in bytes.iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn normalize_read_only_call(input: &HookInput) -> String {
    let tool = input.tool_name.trim().to_ascii_lowercase();
    let target = if !input.file_path.trim().is_empty() {
        normalize_file_path(&input.file_path, &input.cwd)
    } else if let Some(raw) = &input.raw_tool_input {
        [
            "pattern",
            "Pattern",
            "query",
            "Query",
            "path",
            "Path",
            "AbsolutePath",
            "DirectoryPath",
            "SearchDirectory",
            "glob",
        ]
        .iter()
        .filter_map(|k| raw.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string()
    } else {
        input.tool_summary.trim().to_string()
    };

    if target.is_empty() {
        return String::new();
    }
    format!("{tool}:{}", target.to_ascii_lowercase())
}

/// Detects repeating read-only search cycles in `window` (since last edit):
/// - Any 3-gram occurring >= 2 times in `window` (e.g. `[A, B, C, A, B, C]` or
///   `[A, B, C, D, A, B, C]`).
/// - Any 1-gram repeated 3+ times consecutively (`[A, A, A]`).
/// - Any 2-gram repeated 3+ times consecutively (`[A, B, A, B, A, B]`).
fn detect_search_cycle(window: &[String]) -> Option<(String, String)> {
    let n = window.len();

    // 1. Exact 1-gram 3x consecutive repeat: [A, A, A]
    if n >= SEARCH_SHORT_REPEAT_THRESHOLD {
        let last = &window[n - 1];
        if window[n - SEARCH_SHORT_REPEAT_THRESHOLD..n]
            .iter()
            .all(|t| t == last)
        {
            let sig = format!("1g:{:016x}", fnv1a(last));
            return Some((
                format!(
                    "{}x identical read-only call `{}`",
                    SEARCH_SHORT_REPEAT_THRESHOLD,
                    truncate_for_message(last, 48)
                ),
                sig,
            ));
        }
    }

    // 2. Repeating 3-gram: check if the trailing 3-gram appeared earlier in the
    // read-only window (excluding overlapping self-match).
    if n >= SEARCH_NGRAM_LEN * 2 {
        let tail = &window[n - SEARCH_NGRAM_LEN..n];
        for start in 0..=(n - SEARCH_NGRAM_LEN * 2) {
            if &window[start..start + SEARCH_NGRAM_LEN] == tail {
                let joined = tail.join(" -> ");
                let sig = format!("3g:{:016x}", fnv1a(&joined));
                return Some((
                    format!(
                        "repeating 3-gram cycle `{}`",
                        truncate_for_message(&joined, 64)
                    ),
                    sig,
                ));
            }
        }
    }

    // 3. Repeating 2-gram 3x consecutively: [A, B, A, B, A, B]
    if n >= 6 {
        let a = &window[n - 2];
        let b = &window[n - 1];
        if a != b
            && &window[n - 4] == a
            && &window[n - 3] == b
            && &window[n - 6] == a
            && &window[n - 5] == b
        {
            let joined = format!("{a} -> {b}");
            let sig = format!("2g:{:016x}", fnv1a(&joined));
            return Some((
                format!(
                    "3x alternating read-only cycle `{}`",
                    truncate_for_message(&joined, 64)
                ),
                sig,
            ));
        }
    }

    None
}

fn state_file_path(dir: &Path, session_id: &str) -> Option<PathBuf> {
    let sanitized: String = session_id
        .bytes()
        .take(MAX_SESSION_ID_LEN)
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                b as char
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        return None;
    }
    let hash = fnv1a(session_id);
    Some(dir.join(format!("{sanitized}-{hash:016x}.json")))
}

fn prune_stale_state_files(dir: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.take(PRUNE_SCAN).flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if let Ok(modified) = meta.modified() {
                if now.duration_since(modified).unwrap_or_default() > STATE_TTL {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
}

fn trim_front<T>(vec: &mut Vec<T>, max_len: usize) {
    if vec.len() > max_len {
        let excess = vec.len() - max_len;
        vec.drain(0..excess);
    }
}

fn truncate_for_message(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash_failure_input(session_id: &str, tool_use_id: &str, cmd: &str, err: &str) -> HookInput {
        HookInput {
            hook_event_name: "PostToolUseFailure".to_string(),
            session_id: session_id.to_string(),
            tool_use_id: tool_use_id.to_string(),
            tool_name: "Bash".to_string(),
            command: cmd.to_string(),
            error: err.to_string(),
            ..Default::default()
        }
    }

    fn bash_success_input(session_id: &str, tool_use_id: &str, cmd: &str) -> HookInput {
        HookInput {
            hook_event_name: "PostToolUse".to_string(),
            session_id: session_id.to_string(),
            tool_use_id: tool_use_id.to_string(),
            tool_name: "Bash".to_string(),
            command: cmd.to_string(),
            ..Default::default()
        }
    }

    fn edit_input(
        session_id: &str,
        tool_use_id: &str,
        event: &str,
        file_path: &str,
        new_content: &str,
    ) -> HookInput {
        HookInput {
            hook_event_name: event.to_string(),
            session_id: session_id.to_string(),
            tool_use_id: tool_use_id.to_string(),
            tool_name: "Edit".to_string(),
            file_path: file_path.to_string(),
            raw_tool_input: Some(json!({
                "file_path": file_path,
                "new_string": new_content,
            })),
            ..Default::default()
        }
    }

    fn read_only_input(
        session_id: &str,
        tool_use_id: &str,
        tool_name: &str,
        pattern_or_path: &str,
    ) -> HookInput {
        HookInput {
            hook_event_name: "PostToolUse".to_string(),
            session_id: session_id.to_string(),
            tool_use_id: tool_use_id.to_string(),
            tool_name: tool_name.to_string(),
            file_path: if tool_name == "Read" {
                pattern_or_path.to_string()
            } else {
                String::new()
            },
            raw_tool_input: Some(json!({
                "pattern": pattern_or_path,
                "file_path": pattern_or_path,
            })),
            ..Default::default()
        }
    }

    #[test]
    fn command_failure_loop_fires_at_three_identical_normalized_errors() {
        let mut state = SessionLoopState::new();
        let a1 = state.observe_hook(
            &bash_failure_input(
                "s1",
                "t1",
                "cd /repo && cargo test 2>&1 | tail -n 30",
                "error[E0308]: mismatched types at src/lib.rs:42:10 (0.31s)",
            ),
            GuardMode::Advisory,
        );
        assert_eq!(a1, GuardAction::Silent);

        let a2 = state.observe_hook(
            &bash_failure_input(
                "s1",
                "t2",
                "cargo test 2>&1 | head -n 50",
                "error[E0308]: mismatched types at src/lib.rs:44:12 (0.45s)",
            ),
            GuardMode::Advisory,
        );
        assert_eq!(a2, GuardAction::Silent);

        let a3 = state.observe_hook(
            &bash_failure_input(
                "s1",
                "t3",
                "cargo test",
                "\x1b[31merror[E0308]: mismatched types at src/lib.rs:44:12 (0.52s)\x1b[0m",
            ),
            GuardMode::Advisory,
        );
        match a3 {
            GuardAction::Advise(det) => {
                assert_eq!(det.kind, LoopPatternKind::CommandFailureLoop);
                assert_eq!(det.occurrences, 1);
                assert!(det
                    .advisory_message
                    .contains("3x identical error signature"));
            }
            other => panic!("expected Advise, got {other:?}"),
        }
    }

    #[test]
    fn healthy_debugging_with_changing_errors_or_success_resets_counter() {
        let mut state = SessionLoopState::new();
        for (idx, err) in [
            "error[E0308]: mismatched types",
            "error[E0308]: mismatched types",
            "error[E0425]: cannot find value `foo`",
            "error[E0425]: cannot find value `foo`",
            "error[E0599]: no method named `bar`",
        ]
        .iter()
        .enumerate()
        {
            let act = state.observe_hook(
                &bash_failure_input("s2", &format!("t{idx}"), "cargo test", err),
                GuardMode::Advisory,
            );
            assert_eq!(
                act,
                GuardAction::Silent,
                "step {idx} should not false-positive"
            );
        }

        // Success resets streak too.
        assert_eq!(
            state.observe_hook(
                &bash_success_input("s2", "t_ok", "cargo test"),
                GuardMode::Advisory
            ),
            GuardAction::Silent
        );
    }

    #[test]
    fn file_edit_aba_oscillation_detected() {
        let mut state = SessionLoopState::new();
        assert_eq!(
            state.observe_hook(
                &edit_input("s3", "e1", "PostToolUse", "src/main.rs", "fn a() { 1 }"),
                GuardMode::Advisory
            ),
            GuardAction::Silent
        );
        assert_eq!(
            state.observe_hook(
                &edit_input("s3", "e2", "PostToolUse", "src/main.rs", "fn a() { 2 }"),
                GuardMode::Advisory
            ),
            GuardAction::Silent
        );
        let act = state.observe_hook(
            &edit_input("s3", "e3", "PostToolUse", "src/main.rs", "fn a() { 1 }"),
            GuardMode::Advisory,
        );
        match act {
            GuardAction::Advise(det) => {
                assert_eq!(det.kind, LoopPatternKind::EditHashOscillation);
                assert!(det.advisory_message.contains("A-B-A revert cycle"));
            }
            other => panic!("expected EditHashOscillation Advise, got {other:?}"),
        }
    }

    #[test]
    fn file_edit_four_non_converging_writes_without_test_pass_detected_and_reset_by_test_pass() {
        let mut state = SessionLoopState::new();
        // Healthy: 3 writes, then cargo test passes, then 3 more writes -> silent.
        for i in 1..=3 {
            assert_eq!(
                state.observe_hook(
                    &edit_input(
                        "s4",
                        &format!("e{i}"),
                        "PostToolUse",
                        "src/app.rs",
                        &format!("v{i}")
                    ),
                    GuardMode::Advisory
                ),
                GuardAction::Silent
            );
        }
        assert_eq!(
            state.observe_hook(
                &bash_success_input("s4", "ok1", "cargo test"),
                GuardMode::Advisory
            ),
            GuardAction::Silent
        );
        for i in 4..=6 {
            assert_eq!(
                state.observe_hook(
                    &edit_input(
                        "s4",
                        &format!("e{i}"),
                        "PostToolUse",
                        "src/app.rs",
                        &format!("v{i}")
                    ),
                    GuardMode::Advisory
                ),
                GuardAction::Silent
            );
        }

        // 4th write without a passing test triggers EditNonConvergingThrash.
        let act = state.observe_hook(
            &edit_input("s4", "e7", "PostToolUse", "src/app.rs", "v7"),
            GuardMode::Advisory,
        );
        match act {
            GuardAction::Advise(det) => {
                assert_eq!(det.kind, LoopPatternKind::EditNonConvergingThrash);
                assert!(det.advisory_message.contains("4 consecutive edits"));
            }
            other => panic!("expected EditNonConvergingThrash Advise, got {other:?}"),
        }
    }

    #[test]
    fn read_only_three_gram_search_loop_detected_and_cleared_by_edit() {
        let mut state = SessionLoopState::new();
        let seq = [
            ("Grep", "fn dispatch"),
            ("Read", "src/hooks/mod.rs"),
            ("Glob", "src/hooks/*.rs"),
            ("Grep", "fn dispatch"),
            ("Read", "src/hooks/mod.rs"),
        ];
        for (idx, (tool, target)) in seq.iter().enumerate() {
            assert_eq!(
                state.observe_hook(
                    &read_only_input("s5", &format!("r{idx}"), tool, target),
                    GuardMode::Advisory
                ),
                GuardAction::Silent
            );
        }
        // Completing the second 3-gram triggers ReadOnlySearchLoop.
        let act = state.observe_hook(
            &read_only_input("s5", "r5", "Glob", "src/hooks/*.rs"),
            GuardMode::Advisory,
        );
        match act {
            GuardAction::Advise(det) => {
                assert_eq!(det.kind, LoopPatternKind::ReadOnlySearchLoop);
                assert!(det.advisory_message.contains("repeating 3-gram cycle"));
            }
            other => panic!("expected ReadOnlySearchLoop Advise, got {other:?}"),
        }

        // An intervening edit clears the search window so fresh reads do not trigger.
        assert_eq!(
            state.observe_hook(
                &edit_input("s5", "ed1", "PostToolUse", "src/hooks/mod.rs", "updated"),
                GuardMode::Advisory
            ),
            GuardAction::Silent
        );
        assert!(state.search_window.is_empty());
    }

    #[test]
    fn corrupt_state_file_fails_open_and_recovers() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state_dir = tmp.path().join("state");
        let dedupe_dir = tmp.path().join("dedupe");
        fs::create_dir_all(&state_dir).unwrap();
        let path = state_file_path(&state_dir, "corrupt-sess").unwrap();
        fs::write(&path, b"{not valid json!!!").unwrap();

        let out = observe_and_attach_in(
            &state_dir,
            &dedupe_dir,
            "notify",
            &bash_failure_input("corrupt-sess", "t1", "cargo test", "error: boom"),
            HookOutput::silent(),
            GuardMode::Advisory,
        );
        assert!(
            out.is_silent(),
            "first failure after corrupt state must fail open"
        );

        // State file should now be valid JSON again.
        let reloaded = SessionLoopState::load_or_fresh(&state_dir, "corrupt-sess");
        assert_eq!(reloaded.command_failures.len(), 1);
    }

    #[test]
    fn advisory_deduplicated_via_advisory_once_dedupe_in() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state_dir = tmp.path().join("state");
        let dedupe_dir = tmp.path().join("dedupe");

        // Trigger 2 failures first.
        for i in 1..=2 {
            let out = observe_and_attach_in(
                &state_dir,
                &dedupe_dir,
                "notify",
                &bash_failure_input("dedupe-sess", &format!("t{i}"), "cargo test", "error: same"),
                HookOutput::silent(),
                GuardMode::Advisory,
            );
            assert!(out.is_silent());
        }

        // 3rd failure produces an advisory.
        let third = bash_failure_input("dedupe-sess", "t3", "cargo test", "error: same");
        let first_out = observe_and_attach_in(
            &state_dir,
            &dedupe_dir,
            "notify",
            &third,
            HookOutput::silent(),
            GuardMode::Advisory,
        );
        assert!(first_out.system_message.is_some());
        assert!(first_out.hook_specific_output.is_none());

        // Calling advisory_once::dedupe_in a second time for the exact same
        // call & message drops the duplicate advisory.
        let second_copy =
            advisory_once::dedupe_in(&dedupe_dir, "loop-drift-notify", &third, first_out.clone());
        assert!(second_copy.is_silent());
    }

    #[test]
    fn opt_in_gate_mode_escalates_on_post_advisory_thrashing() {
        let mut state = SessionLoopState::new();
        for i in 1..=3 {
            let _ = state.observe_hook(
                &bash_failure_input("gate-sess", &format!("f{i}"), "cargo test", "error: E01"),
                GuardMode::Gate,
            );
        }
        // 4th identical failure triggers post-advisory count == 2.
        let _ = state.observe_hook(
            &bash_failure_input("gate-sess", "f4", "cargo test", "error: E01"),
            GuardMode::Gate,
        );
        // Next PreToolUse for the same failing command escalates to Ask.
        let pre = HookInput {
            hook_event_name: "PreToolUse".to_string(),
            session_id: "gate-sess".to_string(),
            tool_use_id: "pre5".to_string(),
            tool_name: "Bash".to_string(),
            command: "cargo test".to_string(),
            ..Default::default()
        };
        let act = state.observe_hook(&pre, GuardMode::Gate);
        assert!(matches!(act, GuardAction::EscalateGate(_)));
    }

    #[test]
    fn transcript_replay_detects_command_loop_and_accounts_tokens() {
        let calls = vec![
            ToolCall {
                tool: "Bash".to_string(),
                command: Some("cargo test".to_string()),
                result: CallResult::Errored,
                ..Default::default()
            },
            ToolCall {
                tool: USAGE_TOOL.to_string(),
                usage: Some(TokenUsage {
                    input: 1000,
                    output: 200,
                    ..Default::default()
                }),
                ..Default::default()
            },
            ToolCall {
                tool: "Bash".to_string(),
                command: Some("cargo test".to_string()),
                result: CallResult::Errored,
                ..Default::default()
            },
            ToolCall {
                tool: "Bash".to_string(),
                command: Some("cargo test".to_string()),
                result: CallResult::Errored,
                ..Default::default()
            },
            ToolCall {
                tool: USAGE_TOOL.to_string(),
                usage: Some(TokenUsage {
                    input: 5000,
                    output: 500,
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];
        let summary = replay_transcript_calls(&calls);
        assert_eq!(summary.first_detection_step, Some(3));
        assert_eq!(summary.first_detection_tokens, Some(1200));
        assert_eq!(summary.tokens_after_first_detection, 5500);
        assert_eq!(summary.detections.len(), 1);
        assert_eq!(summary.detections[0].1, LoopPatternKind::CommandFailureLoop);
    }
}
