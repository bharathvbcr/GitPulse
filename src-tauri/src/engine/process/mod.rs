// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Process runner, admission gate, environment pinning, and shared-read
//! coalescing.
//!
//! Extracted from `engine::git_cli` so every non-git subprocess (`devmap`, `gh`,
//! `kingfisher`, tool installers, repository hooks, external diff/probes)
//! flows through this seam without importing `git_cli`.

mod clock;
pub(crate) mod deferral_retry;
mod env;
mod gate;
mod not_used;
mod outside;
#[cfg(unix)]
mod pipe_drain;
mod qos;
pub(crate) mod read_cancel;
mod runner;
mod shared_budget;
mod shared_read;
#[cfg(any(not(unix), test))]
mod thread_io;

#[cfg(test)]
mod awaiting_adversarial_tests;
#[cfg(test)]
mod budget_churn_tests;
#[cfg(test)]
mod exec_probe_tests;
#[cfg(all(test, unix))]
mod grace_adversarial_tests;
#[cfg(test)]
mod outside_tests;
// Real child processes signalled by pid (`libc::kill`), which Windows lacks.
#[cfg(all(test, unix))]
pub(crate) mod read_cancel_tests;
#[cfg(test)]
mod run_errors_adversarial_tests;
#[cfg(test)]
mod scrubbed_env_adversarial_tests;
#[cfg(test)]
mod tests;

/// Public for integration tests, which hand git paths it must be able to open.
pub use env::canonicalize_plain;
pub use env::find_external_tool_with;
#[cfg(test)]
pub(crate) use env::simplified_windows_path;
#[cfg(unix)]
pub(crate) use env::start_login_shell_path_probe;
#[cfg(all(test, unix))]
pub(crate) use env::with_login_shell_path_for_test;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use env::XCRUN_GIT_SHIM;
pub(crate) use env::{
    build_capture_command, build_capture_command_in, companion_child_path, extended_child_path,
    external_tool_fallback_dirs, find_companion, find_external_tool, find_in_dirs,
    find_on_path_outside, git_outside, is_credential_env_name, is_executable_file,
    is_outside_known_repositories, is_outside_repository, look_on_path_alone,
    none_is_inside_known_repositories, not_startable, pin_git_environment, plain_path_text,
    program_to_start, resolve_spawn_program_in, resolve_spawn_program_with, PathSource,
    RepositoryFolders, LOGIN_FLAG_SHELLS, NOT_IN_CURRENT_FOLDER,
};
#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(in crate::engine::process) use env::{
    default_child_path_with_env, gui_launch_fallback_dirs, restrict_env_to_allowlist,
    restrict_env_to_allowlist_plus, spawn_candidate_names, windows_gui_launch_fallback_dirs,
    HOME_ENV_VAR, MAX_INHERITED_PATH_BYTES,
};
#[cfg(all(test, target_os = "macos"))]
pub(crate) use env::{developer_dirs, past_xcrun_git_shim, REAL_GIT_DIRS};
#[cfg(test)]
pub(crate) use env::{is_injected_git_env, lc_ctype_from_inherited, strip_injected_git_env};
pub use not_used::where_it_is_written;
pub(crate) use not_used::{for_a_person, not_used};
#[cfg(test)]
pub(crate) use outside::forget_damaged_repositories;
#[cfg(target_os = "macos")]
pub(crate) use outside::is_outside;
pub(crate) use outside::{
    known_repositories, note_repository, on_new_repository, with_working_folder, NotFound,
};

#[cfg(not(test))]
pub use gate::run_process_with_shared_spawn_budget;
#[cfg(test)]
pub(crate) use gate::with_disk_only_answer;
#[cfg(any(not(unix), test))]
pub(in crate::engine::process) use gate::SpawnPermit;
pub(crate) use gate::{
    background_deferral_cause, check_in_process_admission, class_slots, current_admission,
    deferred_under_load_error, grant_post_action_credit_now, is_deferred_under_load, is_shedding,
    is_slot_wait_timeout, load_warning, mark_user_action, production_spawn_rate,
    rate_budget_at_reserve, run_command_scope, with_admission, with_background_processes,
    with_disk_relief, with_spawn_source, with_unmetered_spawn_rate, Admission, SPAWN_QUEUE_BUDGET,
    TIMEOUT_MARKER,
};
pub use gate::{
    carry_admission, current_admission_name, run_as_user_action, run_process_as_background,
    run_process_awaiting_background_budget, run_process_with_unlimited_spawn_rate,
};
#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(in crate::engine::process) use gate::{
    configured_spawn_gate, current_spawn_source, format_gate_report, grant_post_action_credit,
    mark_interactive, marked_repo_is_none, post_action_credits, refusal_message_at, report_label,
    spawn_gate, spawn_limit, AdmissionCounters, BucketLevel, LabelCounts, RefusingBucket,
    CANCELLED_BEFORE_SPAWN, POST_ACTION_CREDIT_REPOS, POST_ACTION_CREDIT_WINDOW,
    UNATTRIBUTED_SOURCE,
};
#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(crate) use gate::{
    frozen_gate, leak_gate, refusal_message, rev_parse_launches_from, spawn_log, spent_gate,
    take_post_action_credit, with_background_budget_wait, Refusal, SpawnGate,
    POST_ACTION_CREDIT_SPAWNS, SLOT_WAIT_SUFFIX,
};
// Their only callers are tests against a bucket of their own, which spawn real
// children and are unix-only.
#[cfg(all(test, unix))]
pub(crate) use gate::{gate_at_reserve, with_gate_for_test};

#[cfg(all(test, unix))]
pub(crate) use gate::hold_credit_open;

#[cfg(all(test, target_os = "macos"))]
pub(crate) use qos::band_outcomes;
pub(crate) use qos::with_background_band;
pub use qos::QosTier;

#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(crate) use read_cancel::CANCELLED_MESSAGE;

#[cfg(all(test, target_os = "macos"))]
pub(crate) use runner::run_observed_with;
pub use runner::{
    byte_tail, capture_command, found_but_failed_detail, is_spawn_not_found, run_captured,
    run_command, run_command_in, run_command_in_env, run_person_launch, CapturedOutput,
    CapturedRun, Incomplete, RunOptions, RunOutcome, DEFAULT_DRAIN_GRACE, DEFAULT_KILL_GRACE,
    DEFAULT_TIMEOUT, MAX_DRAINED_OUTPUT_BYTES, MAX_OUTPUT_BYTES, NETWORK_TIMEOUT,
};
pub(crate) use runner::{
    capture_command_scrubbed, capture_command_with_env, capture_command_with_stdin,
    capture_project_step, classify_tool_probe, is_run_timeout, is_timed_out, last_process_failure,
    note_process_failure, process_failures, run_bounded, run_bounded_capped,
    run_captured_cancellable, run_captured_with_project, run_observed, spawn_streaming,
    text_from_bytes, time_exec_probe, within_deadline, BoundedRun, ExecProbeRun, ExitFacts,
    KeepDeadlinePrefix, OutputStream, ProcessObserver, RunError, StreamingChild, ToolProbe,
};
#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(crate) use runner::{
    forced_failure_active, forced_failure_matches_arg, forced_failure_matches_substr,
    run_with_gate, run_with_gate_options, spawn_labels_during, with_forced_deferral,
    with_forced_spawn_failure, with_forced_spawn_failure_of, with_forced_spawn_failure_then,
};
#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(in crate::engine::process) use runner::{
    is_cancellation, is_own_run_timeout, next_poll_backoff, spawn_error, DRAIN_JOIN_GRACE,
    POLL_BACKOFF_MAX, POLL_BACKOFF_START,
};
pub(in crate::engine::process) use runner::{observe_output, Drained, Stop};

pub use shared_budget::{exhaust_per_user_record, EXHAUST_RECORD_MARKER};
pub(crate) use shared_read::run_read_shared;
#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(in crate::engine::process) use shared_read::{run_read_shared_with, shared_reads};
