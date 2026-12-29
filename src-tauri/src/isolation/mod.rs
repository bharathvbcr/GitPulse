// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Waylode Isolation Engine (Native / Contained / Container postures).
//!
//! Architecture overview: `docs/design/ISOLATION_TIERS.md`.

pub mod apple_container;
pub mod backend;
pub mod devcontainer;
pub mod docker_api;
pub mod effective;
pub mod egress_bridge;
pub mod egress_proxy;
pub mod git_boundary;
pub(crate) mod git_guard;
pub mod git_signing_broker;
pub mod landlock;
pub mod os_sandbox;
pub mod policy;
pub mod provider_sandbox;
pub mod reconcile;
pub(crate) mod repo_env;
pub mod signing_profile;

pub use backend::{
    probe_all_backends, select_backend, BackendProbe, ContainerBackend, ContainerLaneStats,
    ContainerLaunchConfig, ManagedContainerInfo,
};
pub use devcontainer::{
    audit_devcontainer_in_repo, evaluate_devcontainer, parse_devcontainer_jsonc, DevcontainerAudit,
    DevcontainerFinding, DevcontainerSpec, FindingSeverity,
};
pub use egress_proxy::{
    sanitized_child_env, start_egress_proxy, start_egress_proxy_with_audit, EgressAuditEntry,
    EgressAuditLog, EgressDecision, EgressProxyHandle, ProxySecretStore,
};
#[cfg(unix)]
pub use egress_proxy::{start_egress_proxy_unix_with_audit, EgressProxyUnixHandle};
pub use git_boundary::{
    default_container_lane_root, fetch_lane_back_to_host, prepare_isolated_shallow_clone,
    read_host_git_identity, resign_and_push_lane_on_host, validate_container_mounts,
    verify_lane_clone_clean, CloneCleanReport, HostResignPushRequest, HostResignPushResult,
    IsolatedGitLane,
};
pub use os_sandbox::{sanitized_os_sandbox_env, wrap_command, OsSandboxCommand};
pub use policy::{
    can_execute_host_mutation, can_spawn_child, default_protected_home_rel_paths,
    enforce_posture_floor, expand_protected_git_paths, expand_protected_home_paths, load_policy,
    protected_git_admin_rel_paths, recommend_container_limits, resolve_core_hooks_path,
    resolve_git_toplevel, save_policy, ContainerRuntimeKind, CredentialBinding, EffectiveIsolation,
    EgressMode, EgressPolicy, EnterprisePostureFloor, FloorViolation, HostSigningProfile,
    IsolationPolicy, IsolationPosture, IsolationSpawnSpec, ResourceLimits, SandboxOwner,
    SignedEnterpriseFloorBundle, SigningFormat,
};
pub use provider_sandbox::{
    build_claude_permissions_value, build_claude_sandbox_settings, build_claude_sandbox_value,
    detect_git_common_dir_best_effort, reject_bypass_args, resolve_contained_strategy,
    ContainedStrategy,
};
pub use reconcile::{current_boot_id, reconcile_managed_lanes, ReconcileReport};
