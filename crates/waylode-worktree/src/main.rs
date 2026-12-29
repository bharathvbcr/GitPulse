// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Standalone worktree & branch orchestrator, DevMap delta overlay compiler,
//! and lock-free multi-agent coordination CLI for GitPulse.
//!
//! Designed for parallel agentic lanes working concurrently in the same Git
//! repository family:
//! - Zero-copy DevMap shared base graph leases (`stack_lease.json` ->
//!   sealed `0444` `base.sqlite` + mmap `.csr` + lazy `delta.sqlite`)
//! - DevMap-guided `--cone` sparse checkouts (`add_sparse_worktree_zero_copy`)
//!   with selective Copy-on-Write (`clonefile` / `FICLONE`) cache cloning
//! - Explicit Tree-sitter `delta.sqlite` + `RoaringBitmap` dirty CSR node
//!   synchronization (`compile-overlay`)
//! - Lock-free/atomic `<git-common-dir>/gitpulse/lanes/` pre-edit claim bus,
//!   bounded agent-to-agent message ring, and 3-layer collision `radar`
//! - Zero-copy content-addressed `gitpulse-rustc` compilation (`build`) and
//!   cache inspection / pruning (`cache-stats`)
//! - 6-point branch integration verification (`verify`) and ODB-quarantined
//!   squash/non-squash merge pipeline (`merge`, `prune`).

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use waylode_lib::codeintel::{
    load_worktree_overlay, provision_worktree_devmap, provision_worktree_devmap_zero_copy,
    sync_worktree_overlay,
};
use waylode_lib::engine::agent_bus::{
    list_lanes, plan_wave_batch, post_message, read_messages, register_or_update_lane,
    register_or_update_lane_with_file_symbols, release_lane,
    scan_parallel_agent_radar_with_peer_refs, LaunchPreflightRequest, MessageOrigin,
    RadarGateDecision, RadarGateVerdict, RadarLayerCounts, WaveBatchCandidate,
    WaveBatchPlanRequest, MAX_WAVE_PLANNER_CANDIDATES,
};
use waylode_lib::engine::cow_clone::{clone_ignored_caches, CacheSelection};
use waylode_lib::engine::git_reader::compute_default_base;
use waylode_lib::engine::process::capture_command;
use waylode_lib::engine::worktree::{
    expand_sparse_cone_with_devmap, list_worktrees, merge_worktree_pipeline, prune_worktree,
    reap_processes_in_dir, remove_worktree, remove_worktree_argv, resolve_worktree_family,
    user_changed_paths, verify_branch_integration, DevmapMode, DevmapOutcome, WorktreeMergeResult,
    REMOVAL_REFUSED,
};
use waylode_lib::engine::worktree_hooks::HookCaller;
use waylode_lib::engine::worktree_tool::{create_worktree, Contents, NewWorktree};
use waylode_lib::github::{
    build_radar_check_request, parse_github_repo_slug, publish_radar_pr_check,
    publish_radar_pr_check_for_remote, publish_radar_pr_check_for_remote_with_fallback,
    publish_radar_pr_check_with_fallback, RadarCheckOptions, RadarCheckTarget,
    DEFAULT_RADAR_CHECK_NAME,
};
use waylode_lib::ipc_error::CommandError;
use waylode_lib::preflight_policy::{
    LaunchCoordinator, LaunchGateRefusal, LaunchGateRequest, NewWorktreeCheck, PreflightScopeSource,
};
use waylode_lib::repository_trust::TrustedRepoRoot;
use waylode_worktree::build_cache::{
    inspect_or_prune_cache, resolve_build_cache_dir, resolve_repo_build_cache_dir,
    resolve_waylode_rustc_bin, ENV_BUILD_CACHE_DIR, ENV_WORKTREE_ROOT, LEGACY_ENV_BUILD_CACHE_DIR,
    LEGACY_ENV_WORKTREE_ROOT,
};
use waylode_worktree::campaign_formal::{
    audit_repo_campaign, CampaignController, LaneRole, LeaseMode, LeaseScope,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
waylode-worktree — Zero-copy worktree engine, DevMap overlay compiler & parallel agent bus

USAGE:
    waylode-worktree <SUBCOMMAND> [OPTIONS]

GLOBAL OPTIONS:
    --json               Emit structured JSON output on stdout
    -h, --help           Print help information
    -V, --version        Print version

SUBCOMMANDS:
    create               Create a worktree (full, --zero-copy, or DevMap-expanded --sparse)
      --repo <path>      Repository checkout path (required)
      --branch <name>    New branch name (required)
      --base <rev>       Starting branch, tag or commit
      --target <dir>     Explicit absolute target directory
      --sparse <p1,p2>   Comma-separated paths for DevMap-guided sparse --cone checkout
      --zero-copy        Share anchor DevMap SQLite/CSR/CAS via stack_lease.json + base_store_ref.json
      --devmap-mode <m>  DevMap provisioning mode: copy, stacked, zero-copy, or none
      --no-cache         Skip Copy-on-Write ignored build cache cloning
      --exec <cmd>       Guard and run a post-create command (60s timeout)
      --agent <id>       Register the lane in <git-common-dir>/gitpulse/lanes/claims.json
      --files <f1,f2>    Comma-separated repo-relative files/dirs the lane will touch
      --symbols <s1,s2>  Comma-separated symbol names the lane will touch
      --task-id <id>     Optional task ID whose declared files and symbols count too
      --require-preflight Refuse on a preflight finding instead of reporting it
      --force            With --require-preflight: create in spite of the finding (audited)
      --override-reason <text> Reason recorded when --force overrides a finding

      With --files, --symbols or --task-id the lane is checked against the other
      lanes before it is created. The finding is advice: `preflight` in the
      answer carries it and the worktree is created. With --require-preflight
      (which counts --sparse as scope when --files is absent) a finding refuses,
      leaves no worktree or branch behind, and exits 10 on a conflict or 3 when
      the check could not finish or had no scope, or the branch is being
      restacked: that last one --force does not lift, so try again in a moment.
      Claims held by --agent itself are not a conflict.

      A copied DevMap store is refreshed inline before create returns. The answer
      carries devmap_refresh {kind: built|fresh|deferred|cooled_down|busy|failed,
      reason}; devmap_seeded is true only for built or fresh. Any other kind
      (index possibly stale) makes the answer ok:false, names it on stderr and
      exits 3 (done but incomplete, the status waylode-mcp uses for an
      incomplete answer); the worktree still exists and its path is in the
      answer. Exit codes: 0 success, 1 failure, 2 usage error, 3 created but
      the index is not current (or, with --require-preflight, refused because
      the check was incomplete), 10 refused by --require-preflight on a
      conflict. Exit 1 means nothing was created, except when the --exec command
      itself fails: it is judged before anything is created and runs after, so
      read the state back (`status`) before retrying.
      Without --target the worktree goes next to the repository. That is the
      place Waylode vouches for; with Manvi installed, --target is refused,
      and so is a --base that is an expression such as main~1.
      On a large repository the inline build can run up to 900 s (devmap's
      build deadline), longer than waylode-mcp's default 600 s write timeout:
      called through `waylode-mcp call --write`, the create can then end with
      exit 4 (timed out, the ceiling of --timeout-ms is 600000) while the
      worktree may already exist: run this CLI directly for large repositories,
      and read the state back (`status`) before retrying a create.

    switch               Locate an existing branch worktree (or create with --create)
      --repo <path>      Repository checkout path (required)
      --branch <name>    Branch name (required)
      --create           Create worktree if missing
      --base <rev>       Base revision when creating
      --zero-copy        Provision stacked/zero-copy DevMap when creating
      --devmap-mode <m>  DevMap provisioning mode when creating: copy, stacked, zero-copy, or none
      --files, --symbols, --task-id, --require-preflight, --force, --override-reason
                         With --create: the preflight options of `create`

    preflight            Check a planned launch against the other lanes; changes nothing
      --repo <path>      Repository checkout path (required)
      --checkout <dir>   Optional checkout or worktree path (defaults to --repo)
      --branch <name>    Optional target branch name
      --files <f1,f2>    Comma-separated repo-relative files or directories
      --symbols <s1,s2>  Comma-separated symbol names
      --isolate          Evaluate as an isolated worktree launch
      --prompt <text>    Optional task prompt or description for local scope inference
      --task-id <id>     Optional task ID for local scope inference

    plan-wave            Partition up to 20 candidate tasks into conflict-free parallel waves
                         (--candidates or --candidates-file is required)
      --repo <path>      Repository checkout path (required)
      --max-batch-size <n> Maximum candidates per wave (default: 4, clamped 1..=20)
      --candidates <json> Inline JSON array of WaveBatchCandidate objects
      --candidates-file <path> Path to JSON file of WaveBatchCandidate objects (or `-` for stdin)

    isolate              Provision CoW caches and DevMap state into an existing worktree
      --repo <path>      Repository checkout path (required)
      --worktree <dir>   Target worktree path (required)
      --zero-copy        Use stacked/zero-copy DevMap instead of CoW SQLite clone
      --devmap-mode <m>  DevMap provisioning mode: copy, stacked, zero-copy, or none
      --include-venv     Include .venv / venv in CoW cache cloning

    compile-overlay      Compile dirty files into overlay.json + CAS ASTs + RoaringBitmap CSR nodes
      --worktree <dir>   Target worktree path (required)

    expand-cone          Expand scope paths via DevMap file-dependency graph into --cone dirs
      --repo <path>      Repository checkout path (required)
      --paths <p1,p2>    Comma-separated repo-relative file or directory paths (required)

    status               Inspect worktrees, zero-copy vs local DevMap state, overlays & agent lanes
      --repo <path>      Repository checkout path (required)

    claim                Register or update an agent lane's file & symbol intent claims
      --repo <path>      Repository checkout path (required)
      --agent <id>       Agent identifier (required)
      --branch <name>    Branch name (required)
      --worktree <dir>   Worktree path
      --sparse <d1,d2>   Sparse cone directories
      --files <f1,f2>    Claimed repo-relative files or directories
      --symbols <s1,s2>  Claimed symbol names
      --fail-on-conflict Exit 10 with ok:false when claim_conflicts is non-empty

    release              Release a finished agent lane's claim record
      --repo <path>      Repository checkout path (required)
      --agent <id>       Agent identifier (required)

    msg-send             Post a bounded message to <git-common-dir>/gitpulse/lanes/messages.json
      --repo <path>      Repository checkout path (required)
      --from <agent>     Sender agent ID (required)
      --to <agent>       Recipient agent ID (omit for broadcast)
      --kind <kind>      Message kind, e.g. handoff, interface_change, blocker (required)
      --body <text>      Message payload up to 16 KiB (required)
      --branch <name>    Sender branch context

    msg-inbox            Read direct + broadcast coordination messages from the lane bus
      --repo <path>      Repository checkout path (required)
      --agent <id>       Filter inbox for agent ID (omit for all messages)
      --since-seq <n>    Only messages with seq > n (default: 0)

    radar                Run 3-layer collision radar (claims + 1-hop CSR semantic + ODB merge-tree)
      --repo <path>      Repository checkout path (required)
      --branch <name>    Filter reported conflicts to a specific branch (strips refs/heads/ if present)
      --peer-ref <ref>   Peer Git ref to compare against local worktrees via quarantined ODB merge-tree (repeatable)
      --peer-refs <list> Comma-separated peer Git refs to compare against local worktrees
      --fail-on <layers> Comma-separated layers to fail on with exit 10: claim, semantic, odb, all
      --fail-on-incomplete Exit 3 when the radar scan is truncated, has scan_errors, or a code
                           map that exists could not be read (no map at all does not count)
      --publish          Publish radar verdict to GitHub via Check Runs (with Commit Status fallback)
      --publish-target <t> Publish target: auto (default), check-run, or commit-status
      --head-sha <sha>   Commit SHA to publish the PR check against (defaults to HEAD)
      --check-name <n>   GitHub check run / commit status name (default: waylode/collision-radar)
      --details-url <u>  Optional details/target URL for the published PR check

    radar-publish        Publish a saved radar JSON report to GitHub without opening a local repository
      --report <path>    Path to saved `radar --json` or ParallelAgentRadarReport JSON file (required)
      --repo-slug <o/r>  Explicit GitHub owner/repo slug (required; never reads .git/config)
      --head-sha <sha>   Commit SHA to publish the PR check against (required)
      --publish-target <t> Publish target: auto (default), check-run, or commit-status
      --check-name <n>   GitHub check run / commit status name (default: waylode/collision-radar)
      --details-url <u>  Optional details/target URL for the published PR check
      --fail-on-incomplete Publish a failing verdict when the saved scan report is incomplete
      --dry-run          Format and print the GitHub Check Run / Commit Status request without calling gh

    verify               Run the 6-point branch integration verification algorithm
      --repo <path>      Repository checkout path (required)
      --branch <name>    Candidate branch to check (required)
      --target <base>    Target base branch (defaults to repo default base)

    merge                Execute ODB-quarantined worktree merge & teardown pipeline
      --repo <path>      Repository checkout path (required)
      --source <branch>  Source branch to merge (required)
      --target <base>    Target branch (defaults to repo default base)
      --no-squash        Preserve merge commit / fast-forward instead of squash
      --message <msg>    Explicit commit message
      --keep-worktree    Keep worktree and branch after merge

    prune                Prune clean, 6-point-integrated worktrees with process reaping
      --repo <path>      Repository checkout path (required)
      --branch <name>    Restrict pruning to a single branch
      --dry-run          Report prunable worktrees without deleting
      --force            Prune even if unintegrated, and without a pre_remove hook that failed or may not run
      --no-reap          Skip process reaping inside pruned worktrees

    build                Run cargo in a worktree with zero-copy waylode-rustc build caching
      --repo <path>      Repository checkout path (required)
      --worktree <dir>   Target worktree path (defaults to --repo)
      --rustc-wrapper <p> Explicit path to waylode-rustc binary
      -- <cargo args...> Cargo subcommand and flags (defaults to: build)

    cache-stats          Inspect or prune <git-common-dir>/gitpulse/build-cache
      --repo <path>      Repository checkout path (required)
      --prune            Evict oldest blobs and invalidated manifests above --max-bytes
      --max-bytes <n>    Maximum retained blob bytes when --prune is set (default: 4 GiB)

    campaign             Enforce formal multi-lane leases, SHA-256 BULLETIN & sole-integrator commits
      --repo <path>      Repository checkout path (required)
      --action <act>     init | status | audit | register-lane | acquire-lease | release-lease | bulletin | stage | integrate

    land-batch           Batch-land multiple branches onto a target branch via LandQueueRegistry
      --repo <path>      Repository checkout path (required)
      --branches <b1,b2> Comma-separated branch names to land (or repeatable --branch)
      --target <base>    Target branch (defaults to repo default base)
      --squash           Squash each lane into a single commit on target
      --message <msg>    Explicit commit message for landed commits
      --verify-in-scratch Check the candidate out in pooled scratch before advancing target (runs no command: not verified, green ref not advanced)

    proposals            List or sweep persisted ODB conflict proposals (refs/gitpulse/proposals/)
      list | sweep       Action (positional or via --action <list|sweep>)
      --repo <path>      Repository checkout path (required)
      --branch <name>    Target branch filter (optional for list; defaults to repo base for sweep)
      --ttl-secs <n>     Retention TTL in seconds for sweep (default: 7 days)
      --max-per-branch <n> Max retained proposals per branch for sweep (default: 20)

    checkpoint-restore   Restore a worktree's tracked tree to a refs/gitpulse/turns/ checkpoint
      --repo <path>      Repository checkout path (required)
      --worktree <dir>   Target worktree path (defaults to --repo)
      --ref <refname>    Full refs/gitpulse/turns/... checkpoint ref (required)
      --force            Overwrite uncommitted working-tree changes

    ref-inventory        Read-only inventory of non-standard ref namespaces (refs/backup, refs/gitpulse, etc.)
      --repo <path>      Repository checkout path (required)

    hygiene              Inspect or configure default worktree cache hygiene and manual-only opt-out
      --register-root <p> Register a managed repository root for safe default worktree_caches hygiene
      --manual-only      Opt out of automatic unpreviewed worktree_caches reclamation (manual-only cleanup)
      --no-auto-worktree-caches Alias for --manual-only
      --auto-worktree-caches Re-enable automatic worktree_caches reclamation on managed roots
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliDevmapMode {
    Copy,
    Stacked,
    None,
}

impl CliDevmapMode {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "copy" => Ok(Self::Copy),
            "stacked" | "zero-copy" | "zero_copy" => Ok(Self::Stacked),
            "none" | "off" => Ok(Self::None),
            other => Err(format!(
                "invalid --devmap-mode {other:?} (expected copy, stacked, zero-copy, or none)"
            )),
        }
    }

    fn resolve(zero_copy: bool, explicit: Option<Self>) -> Self {
        match explicit {
            Some(mode) => mode,
            None if zero_copy => Self::Stacked,
            None => Self::Copy,
        }
    }

    fn to_engine_mode(self) -> DevmapMode {
        match self {
            Self::Copy => DevmapMode::Copy,
            Self::Stacked => DevmapMode::ZeroCopy,
            Self::None => DevmapMode::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RadarFailLayer {
    Claim,
    Semantic,
    Odb,
}

impl RadarFailLayer {
    fn parse_csv_into(raw: &str, out: &mut Vec<Self>) -> Result<(), String> {
        let mut added = 0usize;
        for part in raw.split(',') {
            let trimmed = part.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.as_str() {
                "claim" | "claims" => {
                    if !out.contains(&Self::Claim) {
                        out.push(Self::Claim);
                    }
                }
                "semantic" => {
                    if !out.contains(&Self::Semantic) {
                        out.push(Self::Semantic);
                    }
                }
                "odb" => {
                    if !out.contains(&Self::Odb) {
                        out.push(Self::Odb);
                    }
                }
                "all" => {
                    for layer in [Self::Claim, Self::Semantic, Self::Odb] {
                        if !out.contains(&layer) {
                            out.push(layer);
                        }
                    }
                }
                other => {
                    return Err(format!(
                        "invalid --fail-on layer {other:?} (expected claim, semantic, odb, or all)"
                    ));
                }
            }
            added += 1;
        }
        if added == 0 {
            return Err("value for --fail-on must not be empty".to_string());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RadarPublishTarget {
    Auto,
    CheckRun,
    CommitStatus,
}

impl RadarPublishTarget {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "check-run" | "check_run" => Ok(Self::CheckRun),
            "commit-status" | "commit_status" => Ok(Self::CommitStatus),
            other => Err(format!(
                "unknown --publish-target '{other}' (expected auto, check-run, or commit-status)"
            )),
        }
    }
}

// One value per run, so its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Help,
    Version,
    Command { json: bool, cmd: Subcommand },
}

#[derive(Debug, PartialEq, Eq)]
enum Subcommand {
    Create {
        repo: String,
        branch: String,
        base: Option<String>,
        target: Option<String>,
        sparse: Vec<String>,
        zero_copy: bool,
        devmap_mode: Option<CliDevmapMode>,
        share_cache: bool,
        exec: Option<String>,
        agent: Option<String>,
        files: Vec<String>,
        symbols: Vec<String>,
        task_id: Option<String>,
        require_preflight: bool,
        force: bool,
        override_reason: Option<String>,
    },
    Switch {
        repo: String,
        branch: String,
        create: bool,
        base: Option<String>,
        zero_copy: bool,
        devmap_mode: Option<CliDevmapMode>,
        files: Vec<String>,
        symbols: Vec<String>,
        task_id: Option<String>,
        require_preflight: bool,
        force: bool,
        override_reason: Option<String>,
    },
    Preflight {
        repo: String,
        checkout: Option<String>,
        branch: Option<String>,
        files: Vec<String>,
        symbols: Vec<String>,
        isolate: bool,
        prompt: Option<String>,
        task_id: Option<String>,
    },
    PlanWave {
        repo: String,
        max_batch_size: usize,
        candidates_file: Option<String>,
        candidates_json: Option<String>,
    },
    Isolate {
        repo: String,
        worktree: String,
        zero_copy: bool,
        devmap_mode: Option<CliDevmapMode>,
        include_venv: bool,
    },
    CompileOverlay {
        worktree: String,
    },
    ExpandCone {
        repo: String,
        paths: Vec<String>,
    },
    Status {
        repo: String,
    },
    Claim {
        repo: String,
        agent: String,
        branch: String,
        worktree: Option<String>,
        sparse: Vec<String>,
        files: Vec<String>,
        symbols: Vec<String>,
        file_symbols: BTreeMap<String, Vec<String>>,
        fail_on_conflict: bool,
    },
    Release {
        repo: String,
        agent: String,
    },
    MsgSend {
        repo: String,
        from: String,
        to: Option<String>,
        kind: String,
        body: String,
        branch: Option<String>,
    },
    MsgInbox {
        repo: String,
        agent: Option<String>,
        since_seq: u64,
    },
    Radar {
        repo: String,
        branch: Option<String>,
        peer_refs: Vec<String>,
        fail_on: Vec<RadarFailLayer>,
        fail_on_incomplete: bool,
        publish: bool,
        publish_target: RadarPublishTarget,
        head_sha: Option<String>,
        check_name: Option<String>,
        details_url: Option<String>,
    },
    RadarPublish {
        report: String,
        repo_slug: String,
        head_sha: String,
        publish_target: RadarPublishTarget,
        check_name: Option<String>,
        details_url: Option<String>,
        fail_on_incomplete: bool,
        dry_run: bool,
    },
    Verify {
        repo: String,
        branch: String,
        target: Option<String>,
    },
    Merge {
        repo: String,
        source: String,
        target: Option<String>,
        squash: bool,
        message: Option<String>,
        remove_wt: bool,
    },
    Prune {
        repo: String,
        branch: Option<String>,
        dry_run: bool,
        force: bool,
        reap: bool,
    },
    Build {
        repo: String,
        worktree: Option<String>,
        rustc_wrapper: Option<String>,
        cargo_args: Vec<String>,
    },
    CacheStats {
        repo: String,
        prune: bool,
        max_bytes: Option<u64>,
    },
    Campaign(Box<CampaignArgs>),
    LandBatch {
        repo: String,
        branches: Vec<String>,
        target: Option<String>,
        squash: bool,
        message: Option<String>,
        verify_in_scratch: bool,
    },
    Proposals(Box<ProposalsArgs>),
    CheckpointRestore {
        repo: String,
        worktree: Option<String>,
        checkpoint_ref: String,
        force: bool,
    },
    RefInventory {
        repo: String,
    },
    Hygiene {
        register_root: Option<String>,
        auto_worktree_caches: Option<bool>,
    },
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ProposalsArgs {
    repo: String,
    action: String,
    branch: Option<String>,
    target_branch: Option<String>,
    source_oid: Option<String>,
    ref_name: Option<String>,
    include_blobs: bool,
    resolutions_json: Option<String>,
    resolutions_file: Option<String>,
    tree_oid: Option<String>,
    expected_proposal_commit_oid: Option<String>,
    expected_target_tip_oid: Option<String>,
    resolver: Option<String>,
    requested_by: Option<String>,
    commit_message: Option<String>,
    session_json: Option<String>,
    resolver_session_json: Option<String>,
    held: bool,
    ttl_secs: Option<u64>,
    max_per_branch: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
struct CampaignArgs {
    repo: String,
    action: String,
    lane: Option<String>,
    role: Option<LaneRole>,
    mode: Option<LeaseMode>,
    files: Vec<String>,
    dirs: Vec<String>,
    kind: Option<String>,
    body: Option<String>,
    base_oid: Option<String>,
    new_oid: Option<String>,
    proposal_id: Option<u64>,
    verified: bool,
}

fn split_csv_into(raw: &str, out: &mut Vec<String>) -> Result<(), String> {
    let mut added = 0usize;
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
            added += 1;
        }
    }
    if added == 0 {
        return Err("list flag value must not be empty".to_string());
    }
    Ok(())
}

fn take_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    let Some(val) = args.get(*idx) else {
        return Err(format!("missing value for {flag}"));
    };
    if val.trim().is_empty() {
        return Err(format!("value for {flag} must not be empty"));
    }
    Ok(val.clone())
}

fn require_flag(opt: Option<String>, flag: &str, sub: &str) -> Result<String, String> {
    opt.ok_or_else(|| format!("{sub} requires {flag}"))
}

fn parse_cli(argv: &[String]) -> Result<Invocation, (bool, String)> {
    let (head, passthrough) = match argv.iter().position(|a| a == "--") {
        Some(sep) => (&argv[..sep], Some(&argv[sep + 1..])),
        None => (argv, None),
    };

    let mut json_mode = false;
    let mut filtered = Vec::with_capacity(head.len());
    for arg in head {
        if arg == "--json" {
            json_mode = true;
        } else {
            filtered.push(arg.clone());
        }
    }

    if filtered.is_empty() {
        return Err((
            json_mode,
            "missing subcommand (run `waylode-worktree --help` for usage)".to_string(),
        ));
    }

    if filtered.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Invocation::Help);
    }
    if filtered.len() == 1 && (filtered[0] == "-V" || filtered[0] == "--version") {
        return Ok(Invocation::Version);
    }

    let sub = filtered[0].as_str();
    let rest = &filtered[1..];
    let map_err = |msg: String| (json_mode, msg);

    if passthrough.is_some() && sub != "build" {
        return Err((
            json_mode,
            format!("{sub} does not accept passthrough arguments after `--`"),
        ));
    }

    let cmd = match sub {
        "create" => {
            let mut repo = None;
            let mut branch = None;
            let mut base = None;
            let mut target = None;
            let mut sparse = Vec::new();
            let mut zero_copy = false;
            let mut devmap_mode = None;
            let mut share_cache = true;
            let mut exec = None;
            let mut agent = None;
            let mut files = Vec::new();
            let mut symbols = Vec::new();
            let mut task_id = None;
            let mut require_preflight = false;
            let mut force = false;
            let mut override_reason = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--base" => base = Some(take_val(rest, &mut i, "--base").map_err(map_err)?),
                    "--target" => {
                        target = Some(take_val(rest, &mut i, "--target").map_err(map_err)?)
                    }
                    "--sparse" => {
                        let v = take_val(rest, &mut i, "--sparse").map_err(map_err)?;
                        split_csv_into(&v, &mut sparse).map_err(map_err)?;
                    }
                    "--zero-copy" => zero_copy = true,
                    "--devmap-mode" => {
                        let v = take_val(rest, &mut i, "--devmap-mode").map_err(map_err)?;
                        devmap_mode = Some(CliDevmapMode::parse(&v).map_err(map_err)?);
                    }
                    "--no-cache" => share_cache = false,
                    "--exec" => exec = Some(take_val(rest, &mut i, "--exec").map_err(map_err)?),
                    "--agent" => agent = Some(take_val(rest, &mut i, "--agent").map_err(map_err)?),
                    "--files" | "--file" => {
                        let v = take_val(rest, &mut i, "--files").map_err(map_err)?;
                        split_csv_into(&v, &mut files).map_err(map_err)?;
                    }
                    "--symbols" | "--symbol" => {
                        let v = take_val(rest, &mut i, "--symbols").map_err(map_err)?;
                        split_csv_into(&v, &mut symbols).map_err(map_err)?;
                    }
                    "--task-id" => {
                        task_id = Some(take_val(rest, &mut i, "--task-id").map_err(map_err)?)
                    }
                    "--require-preflight" => require_preflight = true,
                    "--force" => force = true,
                    "--override-reason" => {
                        override_reason =
                            Some(take_val(rest, &mut i, "--override-reason").map_err(map_err)?)
                    }
                    other => return Err((json_mode, format!("unknown flag for create: {other}"))),
                }
                i += 1;
            }
            Subcommand::Create {
                repo: require_flag(repo, "--repo", "create").map_err(map_err)?,
                branch: require_flag(branch, "--branch", "create").map_err(map_err)?,
                base,
                target,
                sparse,
                zero_copy,
                devmap_mode,
                share_cache,
                exec,
                agent,
                files,
                symbols,
                task_id,
                require_preflight,
                force,
                override_reason,
            }
        }
        "switch" => {
            let mut repo = None;
            let mut branch = None;
            let mut create = false;
            let mut base = None;
            let mut zero_copy = false;
            let mut devmap_mode = None;
            let mut files = Vec::new();
            let mut symbols = Vec::new();
            let mut task_id = None;
            let mut require_preflight = false;
            let mut force = false;
            let mut override_reason = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--create" => create = true,
                    "--base" => base = Some(take_val(rest, &mut i, "--base").map_err(map_err)?),
                    "--zero-copy" => zero_copy = true,
                    "--devmap-mode" => {
                        let v = take_val(rest, &mut i, "--devmap-mode").map_err(map_err)?;
                        devmap_mode = Some(CliDevmapMode::parse(&v).map_err(map_err)?);
                    }
                    "--files" | "--file" => {
                        let v = take_val(rest, &mut i, "--files").map_err(map_err)?;
                        split_csv_into(&v, &mut files).map_err(map_err)?;
                    }
                    "--symbols" | "--symbol" => {
                        let v = take_val(rest, &mut i, "--symbols").map_err(map_err)?;
                        split_csv_into(&v, &mut symbols).map_err(map_err)?;
                    }
                    "--task-id" => {
                        task_id = Some(take_val(rest, &mut i, "--task-id").map_err(map_err)?)
                    }
                    "--require-preflight" => require_preflight = true,
                    "--force" => force = true,
                    "--override-reason" => {
                        override_reason =
                            Some(take_val(rest, &mut i, "--override-reason").map_err(map_err)?)
                    }
                    other => return Err((json_mode, format!("unknown flag for switch: {other}"))),
                }
                i += 1;
            }
            Subcommand::Switch {
                repo: require_flag(repo, "--repo", "switch").map_err(map_err)?,
                branch: require_flag(branch, "--branch", "switch").map_err(map_err)?,
                create,
                base,
                zero_copy,
                devmap_mode,
                files,
                symbols,
                task_id,
                require_preflight,
                force,
                override_reason,
            }
        }
        "preflight" => {
            let mut repo = None;
            let mut checkout = None;
            let mut branch = None;
            let mut files = Vec::new();
            let mut symbols = Vec::new();
            let mut isolate = false;
            let mut prompt = None;
            let mut task_id = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--checkout" => {
                        checkout = Some(take_val(rest, &mut i, "--checkout").map_err(map_err)?)
                    }
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--files" | "--file" => {
                        let v = take_val(rest, &mut i, "--files").map_err(map_err)?;
                        split_csv_into(&v, &mut files).map_err(map_err)?;
                    }
                    "--symbols" | "--symbol" => {
                        let v = take_val(rest, &mut i, "--symbols").map_err(map_err)?;
                        split_csv_into(&v, &mut symbols).map_err(map_err)?;
                    }
                    "--isolate" => isolate = true,
                    "--prompt" => {
                        prompt = Some(take_val(rest, &mut i, "--prompt").map_err(map_err)?)
                    }
                    "--task-id" => {
                        task_id = Some(take_val(rest, &mut i, "--task-id").map_err(map_err)?)
                    }
                    other => {
                        return Err((json_mode, format!("unknown flag for preflight: {other}")))
                    }
                }
                i += 1;
            }
            Subcommand::Preflight {
                repo: require_flag(repo, "--repo", "preflight").map_err(map_err)?,
                checkout,
                branch,
                files,
                symbols,
                isolate,
                prompt,
                task_id,
            }
        }
        "plan-wave" => {
            let mut repo = None;
            let mut max_batch_size: usize = 4;
            let mut candidates_file = None;
            let mut candidates_json = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--max-batch-size" => {
                        let v = take_val(rest, &mut i, "--max-batch-size").map_err(map_err)?;
                        let parsed = v.parse::<usize>().map_err(|_| {
                            (json_mode, format!("invalid --max-batch-size value: {v}"))
                        })?;
                        if parsed == 0 || parsed > MAX_WAVE_PLANNER_CANDIDATES {
                            return Err((
                                json_mode,
                                format!(
                                    "--max-batch-size must be between 1 and {MAX_WAVE_PLANNER_CANDIDATES}"
                                ),
                            ));
                        }
                        max_batch_size = parsed;
                    }
                    "--candidates-file" => {
                        candidates_file =
                            Some(take_val(rest, &mut i, "--candidates-file").map_err(map_err)?)
                    }
                    "--candidates" => {
                        candidates_json =
                            Some(take_val(rest, &mut i, "--candidates").map_err(map_err)?)
                    }
                    other => {
                        return Err((json_mode, format!("unknown flag for plan-wave: {other}")))
                    }
                }
                i += 1;
            }
            if candidates_file.is_some() && candidates_json.is_some() {
                return Err((
                    json_mode,
                    "plan-wave accepts either --candidates or --candidates-file, not both"
                        .to_string(),
                ));
            }
            // An empty plan would read as "nothing collides".
            if candidates_file.is_none() && candidates_json.is_none() {
                return Err((
                    json_mode,
                    "plan-wave requires --candidates or --candidates-file".to_string(),
                ));
            }
            Subcommand::PlanWave {
                repo: require_flag(repo, "--repo", "plan-wave").map_err(map_err)?,
                max_batch_size,
                candidates_file,
                candidates_json,
            }
        }
        "isolate" => {
            let mut repo = None;
            let mut worktree = None;
            let mut zero_copy = false;
            let mut devmap_mode = None;
            let mut include_venv = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--worktree" => {
                        worktree = Some(take_val(rest, &mut i, "--worktree").map_err(map_err)?)
                    }
                    "--zero-copy" => zero_copy = true,
                    "--devmap-mode" => {
                        let v = take_val(rest, &mut i, "--devmap-mode").map_err(map_err)?;
                        devmap_mode = Some(CliDevmapMode::parse(&v).map_err(map_err)?);
                    }
                    "--include-venv" => include_venv = true,
                    other => return Err((json_mode, format!("unknown flag for isolate: {other}"))),
                }
                i += 1;
            }
            Subcommand::Isolate {
                repo: require_flag(repo, "--repo", "isolate").map_err(map_err)?,
                worktree: require_flag(worktree, "--worktree", "isolate").map_err(map_err)?,
                zero_copy,
                devmap_mode,
                include_venv,
            }
        }
        "compile-overlay" => {
            let mut worktree = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--worktree" => {
                        worktree = Some(take_val(rest, &mut i, "--worktree").map_err(map_err)?)
                    }
                    other => {
                        return Err((
                            json_mode,
                            format!("unknown flag for compile-overlay: {other}"),
                        ))
                    }
                }
                i += 1;
            }
            Subcommand::CompileOverlay {
                worktree: require_flag(worktree, "--worktree", "compile-overlay")
                    .map_err(map_err)?,
            }
        }
        "expand-cone" => {
            let mut repo = None;
            let mut paths = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--paths" | "--path" => {
                        let v = take_val(rest, &mut i, "--paths").map_err(map_err)?;
                        split_csv_into(&v, &mut paths).map_err(map_err)?;
                    }
                    other => {
                        return Err((json_mode, format!("unknown flag for expand-cone: {other}")))
                    }
                }
                i += 1;
            }
            if paths.is_empty() {
                return Err((json_mode, "expand-cone requires --paths".to_string()));
            }
            Subcommand::ExpandCone {
                repo: require_flag(repo, "--repo", "expand-cone").map_err(map_err)?,
                paths,
            }
        }
        "status" => {
            let mut repo = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    other => return Err((json_mode, format!("unknown flag for status: {other}"))),
                }
                i += 1;
            }
            Subcommand::Status {
                repo: require_flag(repo, "--repo", "status").map_err(map_err)?,
            }
        }
        "claim" => {
            let mut repo = None;
            let mut agent = None;
            let mut branch = None;
            let mut worktree = None;
            let mut sparse = Vec::new();
            let mut files = Vec::new();
            let mut symbols = Vec::new();
            let mut file_symbols: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut fail_on_conflict = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--agent" => agent = Some(take_val(rest, &mut i, "--agent").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--worktree" => {
                        worktree = Some(take_val(rest, &mut i, "--worktree").map_err(map_err)?)
                    }
                    "--sparse" => {
                        let v = take_val(rest, &mut i, "--sparse").map_err(map_err)?;
                        split_csv_into(&v, &mut sparse).map_err(map_err)?;
                    }
                    "--files" => {
                        let v = take_val(rest, &mut i, "--files").map_err(map_err)?;
                        split_csv_into(&v, &mut files).map_err(map_err)?;
                    }
                    "--symbols" => {
                        let v = take_val(rest, &mut i, "--symbols").map_err(map_err)?;
                        split_csv_into(&v, &mut symbols).map_err(map_err)?;
                    }
                    "--file-symbols" => {
                        let v = take_val(rest, &mut i, "--file-symbols").map_err(map_err)?;
                        let Some((file_part, syms_part)) = v.split_once('=') else {
                            return Err((
                                json_mode,
                                format!(
                                    "invalid --file-symbols value {v:?} (expected <path>=<sym1,sym2>)"
                                ),
                            ));
                        };
                        let file_key = file_part.trim();
                        if file_key.is_empty() {
                            return Err((
                                json_mode,
                                format!("empty file path in --file-symbols value {v:?}"),
                            ));
                        }
                        let entry = file_symbols.entry(file_key.to_string()).or_default();
                        split_csv_into(syms_part, entry).map_err(map_err)?;
                    }
                    "--fail-on-conflict" => fail_on_conflict = true,
                    other => return Err((json_mode, format!("unknown flag for claim: {other}"))),
                }
                i += 1;
            }
            Subcommand::Claim {
                repo: require_flag(repo, "--repo", "claim").map_err(map_err)?,
                agent: require_flag(agent, "--agent", "claim").map_err(map_err)?,
                branch: require_flag(branch, "--branch", "claim").map_err(map_err)?,
                worktree,
                sparse,
                files,
                symbols,
                file_symbols,
                fail_on_conflict,
            }
        }
        "release" => {
            let mut repo = None;
            let mut agent = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--agent" => agent = Some(take_val(rest, &mut i, "--agent").map_err(map_err)?),
                    other => return Err((json_mode, format!("unknown flag for release: {other}"))),
                }
                i += 1;
            }
            Subcommand::Release {
                repo: require_flag(repo, "--repo", "release").map_err(map_err)?,
                agent: require_flag(agent, "--agent", "release").map_err(map_err)?,
            }
        }
        "msg-send" => {
            let mut repo = None;
            let mut from = None;
            let mut to = None;
            let mut kind = None;
            let mut body = None;
            let mut branch = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--from" => from = Some(take_val(rest, &mut i, "--from").map_err(map_err)?),
                    "--to" => to = Some(take_val(rest, &mut i, "--to").map_err(map_err)?),
                    "--kind" => kind = Some(take_val(rest, &mut i, "--kind").map_err(map_err)?),
                    "--body" => body = Some(take_val(rest, &mut i, "--body").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    other => {
                        return Err((json_mode, format!("unknown flag for msg-send: {other}")))
                    }
                }
                i += 1;
            }
            Subcommand::MsgSend {
                repo: require_flag(repo, "--repo", "msg-send").map_err(map_err)?,
                from: require_flag(from, "--from", "msg-send").map_err(map_err)?,
                to,
                kind: require_flag(kind, "--kind", "msg-send").map_err(map_err)?,
                body: require_flag(body, "--body", "msg-send").map_err(map_err)?,
                branch,
            }
        }
        "msg-inbox" => {
            let mut repo = None;
            let mut agent = None;
            let mut since_seq = 0u64;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--agent" => agent = Some(take_val(rest, &mut i, "--agent").map_err(map_err)?),
                    "--since-seq" => {
                        let raw = take_val(rest, &mut i, "--since-seq").map_err(map_err)?;
                        since_seq = raw.parse::<u64>().map_err(|_| {
                            (json_mode, format!("invalid u64 for --since-seq: {raw:?}"))
                        })?;
                    }
                    other => {
                        return Err((json_mode, format!("unknown flag for msg-inbox: {other}")))
                    }
                }
                i += 1;
            }
            Subcommand::MsgInbox {
                repo: require_flag(repo, "--repo", "msg-inbox").map_err(map_err)?,
                agent,
                since_seq,
            }
        }
        "radar" => {
            let mut repo = None;
            let mut branch = None;
            let mut peer_refs = Vec::new();
            let mut fail_on = Vec::new();
            let mut fail_on_incomplete = false;
            let mut publish = false;
            let mut publish_target = RadarPublishTarget::Auto;
            let mut head_sha = None;
            let mut check_name = None;
            let mut details_url = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--peer-ref" => {
                        let raw = take_val(rest, &mut i, "--peer-ref").map_err(map_err)?;
                        if !raw.trim().is_empty() {
                            peer_refs.push(raw.trim().to_string());
                        }
                    }
                    "--peer-refs" => {
                        let raw = take_val(rest, &mut i, "--peer-refs").map_err(map_err)?;
                        for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            peer_refs.push(item.to_string());
                        }
                    }
                    "--fail-on" => {
                        let raw = take_val(rest, &mut i, "--fail-on").map_err(map_err)?;
                        RadarFailLayer::parse_csv_into(&raw, &mut fail_on).map_err(map_err)?;
                    }
                    "--fail-on-incomplete" => fail_on_incomplete = true,
                    "--publish" => publish = true,
                    "--publish-target" => {
                        let raw = take_val(rest, &mut i, "--publish-target").map_err(map_err)?;
                        publish_target = RadarPublishTarget::parse(&raw).map_err(map_err)?;
                    }
                    "--head-sha" => {
                        head_sha = Some(take_val(rest, &mut i, "--head-sha").map_err(map_err)?)
                    }
                    "--check-name" => {
                        check_name = Some(take_val(rest, &mut i, "--check-name").map_err(map_err)?)
                    }
                    "--details-url" => {
                        details_url =
                            Some(take_val(rest, &mut i, "--details-url").map_err(map_err)?)
                    }
                    other => return Err((json_mode, format!("unknown flag for radar: {other}"))),
                }
                i += 1;
            }
            Subcommand::Radar {
                repo: require_flag(repo, "--repo", "radar").map_err(map_err)?,
                branch,
                peer_refs,
                fail_on,
                fail_on_incomplete,
                publish,
                publish_target,
                head_sha,
                check_name,
                details_url,
            }
        }
        "radar-publish" => {
            let mut report = None;
            let mut repo_slug = None;
            let mut head_sha = None;
            let mut publish_target = RadarPublishTarget::Auto;
            let mut check_name = None;
            let mut details_url = None;
            let mut fail_on_incomplete = false;
            let mut dry_run = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--report" => {
                        report = Some(take_val(rest, &mut i, "--report").map_err(map_err)?)
                    }
                    "--repo-slug" => {
                        repo_slug = Some(take_val(rest, &mut i, "--repo-slug").map_err(map_err)?)
                    }
                    "--head-sha" => {
                        head_sha = Some(take_val(rest, &mut i, "--head-sha").map_err(map_err)?)
                    }
                    "--publish-target" => {
                        let raw = take_val(rest, &mut i, "--publish-target").map_err(map_err)?;
                        publish_target = RadarPublishTarget::parse(&raw).map_err(map_err)?;
                    }
                    "--check-name" => {
                        check_name = Some(take_val(rest, &mut i, "--check-name").map_err(map_err)?)
                    }
                    "--details-url" => {
                        details_url =
                            Some(take_val(rest, &mut i, "--details-url").map_err(map_err)?)
                    }
                    "--fail-on-incomplete" => fail_on_incomplete = true,
                    "--dry-run" => dry_run = true,
                    other => {
                        return Err((
                            json_mode,
                            format!("unknown flag for radar-publish: {other}"),
                        ))
                    }
                }
                i += 1;
            }
            Subcommand::RadarPublish {
                report: require_flag(report, "--report", "radar-publish").map_err(map_err)?,
                repo_slug: require_flag(repo_slug, "--repo-slug", "radar-publish")
                    .map_err(map_err)?,
                head_sha: require_flag(head_sha, "--head-sha", "radar-publish").map_err(map_err)?,
                publish_target,
                check_name,
                details_url,
                fail_on_incomplete,
                dry_run,
            }
        }
        "verify" => {
            let mut repo = None;
            let mut branch = None;
            let mut target = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--target" => {
                        target = Some(take_val(rest, &mut i, "--target").map_err(map_err)?)
                    }
                    other => return Err((json_mode, format!("unknown flag for verify: {other}"))),
                }
                i += 1;
            }
            Subcommand::Verify {
                repo: require_flag(repo, "--repo", "verify").map_err(map_err)?,
                branch: require_flag(branch, "--branch", "verify").map_err(map_err)?,
                target,
            }
        }
        "merge" => {
            let mut repo = None;
            let mut source = None;
            let mut target = None;
            let mut squash = true;
            let mut message = None;
            let mut remove_wt = true;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--source" => {
                        source = Some(take_val(rest, &mut i, "--source").map_err(map_err)?)
                    }
                    "--target" => {
                        target = Some(take_val(rest, &mut i, "--target").map_err(map_err)?)
                    }
                    "--no-squash" => squash = false,
                    "--message" => {
                        message = Some(take_val(rest, &mut i, "--message").map_err(map_err)?)
                    }
                    "--keep-worktree" => remove_wt = false,
                    other => return Err((json_mode, format!("unknown flag for merge: {other}"))),
                }
                i += 1;
            }
            Subcommand::Merge {
                repo: require_flag(repo, "--repo", "merge").map_err(map_err)?,
                source: require_flag(source, "--source", "merge").map_err(map_err)?,
                target,
                squash,
                message,
                remove_wt,
            }
        }
        "prune" => {
            let mut repo = None;
            let mut branch = None;
            let mut dry_run = false;
            let mut force = false;
            let mut reap = true;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--dry-run" => dry_run = true,
                    "--force" => force = true,
                    "--no-reap" => reap = false,
                    other => return Err((json_mode, format!("unknown flag for prune: {other}"))),
                }
                i += 1;
            }
            Subcommand::Prune {
                repo: require_flag(repo, "--repo", "prune").map_err(map_err)?,
                branch,
                dry_run,
                force,
                reap,
            }
        }
        "build" => {
            let mut repo = None;
            let mut worktree = None;
            let mut rustc_wrapper = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--worktree" => {
                        worktree = Some(take_val(rest, &mut i, "--worktree").map_err(map_err)?)
                    }
                    "--rustc-wrapper" => {
                        rustc_wrapper =
                            Some(take_val(rest, &mut i, "--rustc-wrapper").map_err(map_err)?)
                    }
                    other => return Err((json_mode, format!("unknown flag for build: {other}"))),
                }
                i += 1;
            }
            let cargo_args = match passthrough {
                Some([]) => {
                    return Err((
                        json_mode,
                        "build requires at least one cargo argument after `--`".to_string(),
                    ))
                }
                Some(args) => args.to_vec(),
                None => vec!["build".to_string()],
            };
            Subcommand::Build {
                repo: require_flag(repo, "--repo", "build").map_err(map_err)?,
                worktree,
                rustc_wrapper,
                cargo_args,
            }
        }
        "cache-stats" => {
            let mut repo = None;
            let mut prune = false;
            let mut max_bytes = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--prune" => prune = true,
                    "--max-bytes" => {
                        let raw = take_val(rest, &mut i, "--max-bytes").map_err(map_err)?;
                        let parsed = raw.parse::<u64>().map_err(|_| {
                            (json_mode, format!("invalid u64 for --max-bytes: {raw:?}"))
                        })?;
                        max_bytes = Some(parsed);
                    }
                    other => {
                        return Err((json_mode, format!("unknown flag for cache-stats: {other}")))
                    }
                }
                i += 1;
            }
            Subcommand::CacheStats {
                repo: require_flag(repo, "--repo", "cache-stats").map_err(map_err)?,
                prune,
                max_bytes,
            }
        }
        "campaign" => {
            let mut repo = None;
            let mut action = None;
            let mut lane = None;
            let mut role = None;
            let mut mode = None;
            let mut files = Vec::new();
            let mut dirs = Vec::new();
            let mut kind = None;
            let mut body = None;
            let mut base_oid = None;
            let mut new_oid = None;
            let mut proposal_id = None;
            let mut verified = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--action" => {
                        action = Some(take_val(rest, &mut i, "--action").map_err(map_err)?)
                    }
                    "--lane" => lane = Some(take_val(rest, &mut i, "--lane").map_err(map_err)?),
                    "--role" => {
                        let raw = take_val(rest, &mut i, "--role").map_err(map_err)?;
                        role = Some(match raw.trim().to_ascii_lowercase().as_str() {
                            "worker" => LaneRole::Worker,
                            "integrator" => LaneRole::Integrator,
                            other => {
                                return Err((
                                    json_mode,
                                    format!(
                                        "invalid --role {other:?} (expected worker or integrator)"
                                    ),
                                ))
                            }
                        });
                    }
                    "--mode" => {
                        let raw = take_val(rest, &mut i, "--mode").map_err(map_err)?;
                        mode = Some(match raw.trim().to_ascii_lowercase().as_str() {
                            "read" => LeaseMode::Read,
                            "write" => LeaseMode::Write,
                            other => {
                                return Err((
                                    json_mode,
                                    format!("invalid --mode {other:?} (expected read or write)"),
                                ))
                            }
                        });
                    }
                    "--files" => {
                        let v = take_val(rest, &mut i, "--files").map_err(map_err)?;
                        split_csv_into(&v, &mut files).map_err(map_err)?;
                    }
                    "--dirs" => {
                        let v = take_val(rest, &mut i, "--dirs").map_err(map_err)?;
                        split_csv_into(&v, &mut dirs).map_err(map_err)?;
                    }
                    "--kind" => kind = Some(take_val(rest, &mut i, "--kind").map_err(map_err)?),
                    "--body" => body = Some(take_val(rest, &mut i, "--body").map_err(map_err)?),
                    "--base-oid" => {
                        base_oid = Some(take_val(rest, &mut i, "--base-oid").map_err(map_err)?)
                    }
                    "--new-oid" => {
                        new_oid = Some(take_val(rest, &mut i, "--new-oid").map_err(map_err)?)
                    }
                    "--proposal-id" => {
                        let raw = take_val(rest, &mut i, "--proposal-id").map_err(map_err)?;
                        let parsed = raw.parse::<u64>().map_err(|_| {
                            (json_mode, format!("invalid u64 for --proposal-id: {raw:?}"))
                        })?;
                        proposal_id = Some(parsed);
                    }
                    "--verified" => verified = true,
                    other => {
                        return Err((json_mode, format!("unknown flag for campaign: {other}")))
                    }
                }
                i += 1;
            }
            Subcommand::Campaign(Box::new(CampaignArgs {
                repo: require_flag(repo, "--repo", "campaign").map_err(map_err)?,
                action: require_flag(action, "--action", "campaign").map_err(map_err)?,
                lane,
                role,
                mode,
                files,
                dirs,
                kind,
                body,
                base_oid,
                new_oid,
                proposal_id,
                verified,
            }))
        }
        "land-batch" => {
            let mut repo = None;
            let mut branches = Vec::new();
            let mut target = None;
            let mut squash = false;
            let mut message = None;
            let mut verify_in_scratch = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branches" => {
                        let v = take_val(rest, &mut i, "--branches").map_err(map_err)?;
                        split_csv_into(&v, &mut branches).map_err(map_err)?;
                    }
                    "--branch" => {
                        branches.push(take_val(rest, &mut i, "--branch").map_err(map_err)?);
                    }
                    "--target" => {
                        target = Some(take_val(rest, &mut i, "--target").map_err(map_err)?)
                    }
                    "--squash" => squash = true,
                    "--message" => {
                        message = Some(take_val(rest, &mut i, "--message").map_err(map_err)?)
                    }
                    "--verify-in-scratch" => verify_in_scratch = true,
                    other => {
                        return Err((json_mode, format!("unknown flag for land-batch: {other}")))
                    }
                }
                i += 1;
            }
            if branches.is_empty() {
                return Err((
                    json_mode,
                    "land-batch requires --branches <b1,b2,...> or --branch <name>".to_string(),
                ));
            }
            Subcommand::LandBatch {
                repo: require_flag(repo, "--repo", "land-batch").map_err(map_err)?,
                branches,
                target,
                squash,
                message,
                verify_in_scratch,
            }
        }
        "proposals" => {
            let mut repo = None;
            let mut action = None;
            let mut branch = None;
            let mut target_branch = None;
            let mut source_oid = None;
            let mut ref_name = None;
            let mut include_blobs = false;
            let mut resolutions_json = None;
            let mut resolutions_file = None;
            let mut tree_oid = None;
            let mut expected_proposal_commit_oid = None;
            let mut expected_target_tip_oid = None;
            let mut resolver = None;
            let mut requested_by = None;
            let mut commit_message = None;
            let mut session_json = None;
            let mut resolver_session_json = None;
            let mut held = false;
            let mut ttl_secs = None;
            let mut max_per_branch = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "list" | "read" | "land" | "drop" | "sweep" if action.is_none() => {
                        action = Some(rest[i].clone());
                    }
                    "--action" => {
                        action = Some(take_val(rest, &mut i, "--action").map_err(map_err)?)
                    }
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
                    "--target" | "--target-branch" => {
                        target_branch =
                            Some(take_val(rest, &mut i, "--target-branch").map_err(map_err)?)
                    }
                    "--source-oid" => {
                        source_oid = Some(take_val(rest, &mut i, "--source-oid").map_err(map_err)?)
                    }
                    "--ref" | "--ref-name" | "--proposal-ref" => {
                        ref_name = Some(take_val(rest, &mut i, "--ref").map_err(map_err)?)
                    }
                    "--include-blobs" => include_blobs = true,
                    "--resolutions-json" => {
                        resolutions_json =
                            Some(take_val(rest, &mut i, "--resolutions-json").map_err(map_err)?)
                    }
                    "--resolutions-file" => {
                        resolutions_file =
                            Some(take_val(rest, &mut i, "--resolutions-file").map_err(map_err)?)
                    }
                    "--tree-oid" => {
                        tree_oid = Some(take_val(rest, &mut i, "--tree-oid").map_err(map_err)?)
                    }
                    "--expected-proposal-oid" => {
                        expected_proposal_commit_oid = Some(
                            take_val(rest, &mut i, "--expected-proposal-oid").map_err(map_err)?,
                        )
                    }
                    "--expected-target-tip" => {
                        expected_target_tip_oid =
                            Some(take_val(rest, &mut i, "--expected-target-tip").map_err(map_err)?)
                    }
                    "--resolver" => {
                        resolver = Some(take_val(rest, &mut i, "--resolver").map_err(map_err)?)
                    }
                    "--requested-by" => {
                        requested_by =
                            Some(take_val(rest, &mut i, "--requested-by").map_err(map_err)?)
                    }
                    "--message" | "--commit-message" => {
                        commit_message = Some(take_val(rest, &mut i, "--message").map_err(map_err)?)
                    }
                    "--session-json" => {
                        session_json =
                            Some(take_val(rest, &mut i, "--session-json").map_err(map_err)?)
                    }
                    "--resolver-session-json" => {
                        resolver_session_json = Some(
                            take_val(rest, &mut i, "--resolver-session-json").map_err(map_err)?,
                        )
                    }
                    "--held" => held = true,
                    "--ttl-secs" => {
                        let raw = take_val(rest, &mut i, "--ttl-secs").map_err(map_err)?;
                        let parsed = raw.parse::<u64>().map_err(|_| {
                            (json_mode, format!("invalid u64 for --ttl-secs: {raw:?}"))
                        })?;
                        ttl_secs = Some(parsed);
                    }
                    "--max-per-branch" => {
                        let raw = take_val(rest, &mut i, "--max-per-branch").map_err(map_err)?;
                        let parsed = raw.parse::<usize>().map_err(|_| {
                            (
                                json_mode,
                                format!("invalid usize for --max-per-branch: {raw:?}"),
                            )
                        })?;
                        max_per_branch = Some(parsed);
                    }
                    other => {
                        return Err((json_mode, format!("unknown flag for proposals: {other}")))
                    }
                }
                i += 1;
            }
            let act = action.ok_or_else(|| {
                (
                    json_mode,
                    "proposals requires `list`, `read`, `land`, `drop`, or `sweep` (positional or via --action)".to_string(),
                )
            })?;
            let normalized = act.trim().to_ascii_lowercase();
            if !matches!(
                normalized.as_str(),
                "list" | "read" | "land" | "drop" | "sweep"
            ) {
                return Err((
                    json_mode,
                    format!("unknown proposals action {act:?} (expected list, read, land, drop, or sweep)"),
                ));
            }
            Subcommand::Proposals(Box::new(ProposalsArgs {
                repo: require_flag(repo, "--repo", "proposals").map_err(map_err)?,
                action: normalized,
                branch,
                target_branch,
                source_oid,
                ref_name,
                include_blobs,
                resolutions_json,
                resolutions_file,
                tree_oid,
                expected_proposal_commit_oid,
                expected_target_tip_oid,
                resolver,
                requested_by,
                commit_message,
                session_json,
                resolver_session_json,
                held,
                ttl_secs,
                max_per_branch,
            }))
        }
        "checkpoint-restore" => {
            let mut repo = None;
            let mut worktree = None;
            let mut checkpoint_ref = None;
            let mut force = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--worktree" => {
                        worktree = Some(take_val(rest, &mut i, "--worktree").map_err(map_err)?)
                    }
                    "--ref" => {
                        checkpoint_ref = Some(take_val(rest, &mut i, "--ref").map_err(map_err)?)
                    }
                    "--force" => force = true,
                    other => {
                        return Err((
                            json_mode,
                            format!("unknown flag for checkpoint-restore: {other}"),
                        ))
                    }
                }
                i += 1;
            }
            Subcommand::CheckpointRestore {
                repo: require_flag(repo, "--repo", "checkpoint-restore").map_err(map_err)?,
                worktree,
                checkpoint_ref: require_flag(checkpoint_ref, "--ref", "checkpoint-restore")
                    .map_err(map_err)?,
                force,
            }
        }
        "ref-inventory" => {
            let mut repo = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    other => {
                        return Err((
                            json_mode,
                            format!("unknown flag for ref-inventory: {other}"),
                        ))
                    }
                }
                i += 1;
            }
            Subcommand::RefInventory {
                repo: require_flag(repo, "--repo", "ref-inventory").map_err(map_err)?,
            }
        }
        "hygiene" => {
            let mut register_root = None;
            let mut auto_worktree_caches = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--register-root" => {
                        register_root =
                            Some(take_val(rest, &mut i, "--register-root").map_err(map_err)?)
                    }
                    "--manual-only" | "--no-auto-worktree-caches" => {
                        auto_worktree_caches = Some(false)
                    }
                    "--auto-worktree-caches" => auto_worktree_caches = Some(true),
                    "--status" => {}
                    other => return Err((json_mode, format!("unknown flag for hygiene: {other}"))),
                }
                i += 1;
            }
            Subcommand::Hygiene {
                register_root,
                auto_worktree_caches,
            }
        }
        other => {
            return Err((
                json_mode,
                format!("unknown subcommand {other:?} (run `waylode-worktree --help` for usage)"),
            ))
        }
    };

    Ok(Invocation::Command {
        json: json_mode,
        cmd,
    })
}

/// Runs `cmd`. A command that makes a worktree is the user's own action, so it
/// is admitted as one: this process starts in the background class (its other
/// commands are optional reads that the shared git spawn budget may shed), but
/// a `create` that exits 1 because its `git worktree add` was deferred, or 3
/// because the inline index refresh after it was, fails the one thing that was
/// asked for. The rest keep the process default.
fn execute_admitted(cmd: Subcommand) -> Result<Value, String> {
    if matches!(
        cmd,
        Subcommand::Create { .. }
            | Subcommand::Switch { .. }
            | Subcommand::Isolate { .. }
            | Subcommand::LandBatch { .. }
            | Subcommand::CheckpointRestore { .. }
    ) {
        waylode_lib::engine::process::run_as_user_action(|| execute_subcommand(cmd))
    } else {
        execute_subcommand(cmd)
    }
}

/// How a refusal by the command gate begins (`PolicyVerdict::refusal`).
const REFUSED: &str = "Blocked by ";

/// The same inside a longer message, with the words a path would not have.
const REFUSED_BY_MANVI: &str = "Blocked by the MANVI harness [";

const REMOVE_IN_APP: &str =
    "The person can remove it in the Worktrees panel of the Waylode app. Files that Git ignores \
     there are deleted with it.";

const FORCED_PRUNE_IN_APP: &str =
    "This worktree was not removed. Forcing skips the check for unsaved and unmerged work, so \
     only a person may do it, in the Worktrees panel of the Waylode app.";

const LAND_IN_APP: &str = "A refused branch was not landed. Land it in the Waylode app.";

const RESTORE_IN_APP: &str =
    "Nothing was restored. Restore the checkpoint in the Waylode app, under Turn checkpoints, \
     which asks before it replaces unsaved changes.";

/// `refusal` with what the person can do instead. Any other failure stays as it is.
fn say_what_instead(refusal: String, instead: &str) -> String {
    if refusal.starts_with(REFUSED) {
        format!("{refusal}\n{instead}")
    } else {
        refusal
    }
}

/// What to say of a merge that worked and left its worktree in place: the
/// engine's own reason. Where to remove it is said only when the gate refused.
fn worktree_stays(merged: &WorktreeMergeResult) -> Option<String> {
    let why = merged.worktree_kept_reason.as_deref()?;
    if !merged.ok || merged.worktree_removed {
        return None;
    }
    let mut said = format!(
        "{} was merged into {}. Its worktree and branch stay: {why}",
        merged.source_branch, merged.target_branch
    );
    if why.starts_with(REMOVAL_REFUSED) {
        said.push('\n');
        said.push_str(REMOVE_IN_APP);
    }
    Some(said)
}

/// Whether a preflight refusal says that the check has no answer, not that it
/// found a conflict: nothing was named, it could not finish, or the branch is
/// being restacked right now.
fn preflight_has_no_answer(code: &str) -> bool {
    matches!(
        code,
        "preflight_degraded" | "preflight_error" | "branch_held"
    )
}

fn preflight_refusal_json(repo: &str, branch: &str, refusal: Box<LaunchGateRefusal>) -> Value {
    let collision = refusal.code == "preflight_conflict";
    let incomplete = preflight_has_no_answer(&refusal.code);
    json!({
        "ok": false,
        "refused": true,
        "code": refusal.code,
        "reason": refusal.reason,
        "repo_path": repo,
        "branch": branch,
        "collision": collision,
        "incomplete": incomplete,
        "policy": refusal.policy,
        "inferred_scope": refusal.inferred_scope,
        "preflight": refusal.verdict,
    })
}

fn execute_subcommand(cmd: Subcommand) -> Result<Value, String> {
    match cmd {
        Subcommand::Create {
            repo,
            branch,
            base,
            target,
            sparse,
            zero_copy,
            devmap_mode,
            share_cache,
            exec,
            agent,
            files,
            symbols,
            task_id,
            require_preflight,
            force,
            override_reason,
        } => {
            let trusted =
                TrustedRepoRoot::require(Path::new(&repo)).map_err(CommandError::into_message)?;
            #[cfg(unix)]
            let exec_argv = exec.as_deref().map(|cmd| ["sh", "-c", cmd]);
            #[cfg(windows)]
            let exec_argv = exec.as_deref().map(|cmd| ["cmd", "/C", cmd]);
            // Judged before anything exists, so a refusal leaves no worktree and
            // no branch behind. The words are the caller's own.
            if let Some(argv) = &exec_argv {
                waylode_lib::harness::guard_command(&repo, argv)?;
            }
            // Before anything exists, so a required check that refuses leaves no
            // worktree and no branch behind.
            let preflight = match LaunchCoordinator::for_repo(&repo).check_new_worktree(
                &trusted,
                NewWorktreeCheck {
                    repo_path: repo.clone(),
                    branch: branch.clone(),
                    files: files.clone(),
                    symbols: symbols.clone(),
                    task_id,
                    sparse_paths: sparse.clone(),
                    agent_id: agent.clone(),
                    session_id: None,
                    required: require_preflight,
                    force,
                    override_reason,
                    caller: "cli.waylode_worktree.create".to_string(),
                },
            ) {
                Ok(preflight) => preflight,
                Err(refusal) => return Ok(preflight_refusal_json(&repo, &branch, refusal)),
            };
            let claimed_files = if files.is_empty() { &sparse } else { &files };
            let asked = |contents| NewWorktree {
                repo: &repo,
                branch: &branch,
                base: base.as_deref(),
                target: target.as_deref(),
                contents,
                caller: HookCaller::Agent,
            };
            let effective_mode = CliDevmapMode::resolve(zero_copy, devmap_mode);

            // Only the inline refresh of a copied store reports an outcome.
            let mut devmap_refresh: Option<Value> = None;
            // Why a stacked (zero-copy) lane came out without a shared store.
            let mut zero_copy_refused: Option<String> = None;
            // Why the repository's post_create hooks did not run.
            let mut hook_notice: Option<String> = None;
            let (worktree_path, devmap_seeded, zero_copy_devmap, sparse_cone) = if !sparse
                .is_empty()
            {
                let created = create_worktree(&asked(Contents::Sparse {
                    scope: &sparse,
                    share_caches: share_cache,
                }))
                .map_err(CommandError::into_message)?;
                (
                    created.path,
                    created.zero_copy_devmap,
                    created.zero_copy_devmap,
                    created.sparse_cone,
                )
            } else if effective_mode == CliDevmapMode::Stacked {
                let path = create_worktree(&asked(Contents::Nothing))
                    .map_err(CommandError::into_message)?
                    .path;
                let mut zc_seeded = false;
                match resolve_worktree_family(&repo, &path) {
                    Err(e) => {
                        zero_copy_refused = Some(format!(
                            "could not resolve the worktree family: {}",
                            e.into_message()
                        ));
                    }
                    Ok(family) => {
                        let selection = CacheSelection::for_new_worktree();
                        let (_, dev_res) = std::thread::scope(|scope| {
                            let c =
                                scope.spawn(waylode_lib::engine::process::carry_admission(|| {
                                    if share_cache {
                                        let _ = clone_ignored_caches(
                                            &family.anchor,
                                            &family.worktree,
                                            &selection,
                                        );
                                    }
                                }));
                            let d =
                                scope.spawn(waylode_lib::engine::process::carry_admission(|| {
                                    provision_worktree_devmap_zero_copy(
                                        &family.anchor,
                                        &family.worktree,
                                    )
                                }));
                            let _ = c.join();
                            ((), d.join())
                        });
                        // A lane without a shared store is still a usable lane,
                        // but the caller is told why it got one, not just `false`.
                        match dev_res {
                            Ok(Ok(p)) => {
                                zc_seeded = p.seeded && p.zero_copy_base_ref;
                                if !zc_seeded {
                                    zero_copy_refused = Some(format!(
                                    "the donor store was not shared (seeded: {}, zero-copy base ref: {})",
                                    p.seeded, p.zero_copy_base_ref
                                ));
                                }
                            }
                            Ok(Err(e)) => zero_copy_refused = Some(e.into_message()),
                            Err(_) => {
                                zero_copy_refused =
                                    Some("zero-copy provisioning panicked".to_string());
                            }
                        }
                    }
                }
                (path, zc_seeded, zc_seeded, None)
            } else {
                // The store is seeded whether or not build caches are shared:
                // a worktree without one is cold-built by DevMap's own hook
                // (`add_worktree_extended` seeds none, so `--share-cache`
                // used to leave every such worktree unseeded).
                let created = create_worktree(&asked(Contents::Seeded {
                    share_caches: share_cache,
                    devmap: effective_mode.to_engine_mode(),
                }))
                .map_err(CommandError::into_message)?;
                let seeded = matches!(created.devmap, DevmapOutcome::Provisioned { .. });
                let refresh = (seeded && effective_mode == CliDevmapMode::Copy)
                    // This process exits when the command returns, and a
                    // background build would die with it.
                    .then(|| refresh_seeded_inline(&created.path));
                let current = refresh.as_ref().is_none_or(|r| r.current);
                devmap_refresh = refresh.map(|r| r.report);
                hook_notice = created.hook_notice;
                (created.path, seeded && current, false, None)
            };

            let lane_claim = if let Some(ref agent_id) = agent {
                let cone_vec = sparse_cone.clone().unwrap_or_default();
                Some(
                    register_or_update_lane(
                        &repo,
                        agent_id,
                        &branch,
                        Some(&worktree_path),
                        &cone_vec,
                        claimed_files,
                        &symbols,
                    )
                    .map_err(CommandError::into_message)?,
                )
            } else {
                None
            };

            let mut cmd_out = None;
            if let Some([prog, prog_args @ ..]) = &exec_argv {
                let cache_env_pairs = waylode_lib::terminal::resolve_shared_build_cache_env(
                    Path::new(&worktree_path),
                );
                let cache_env_refs: Vec<(&str, &str)> = cache_env_pairs
                    .iter()
                    .map(|(k, v)| (*k, v.as_str()))
                    .collect();
                let output = capture_command(
                    prog,
                    prog_args,
                    Some(Path::new(&worktree_path)),
                    Duration::from_secs(60),
                    &cache_env_refs,
                )
                .map_err(CommandError::into_message)?;
                let mut combined = output.stdout_text();
                if !output.success {
                    let stderr = output.stderr_text();
                    if !stderr.is_empty() {
                        if !combined.is_empty() && !combined.ends_with('\n') {
                            combined.push('\n');
                        }
                        combined.push_str(&stderr);
                    }
                    return Err(format!(
                        "exec command exited with status {}: {}",
                        output.status_code,
                        combined.trim()
                    ));
                }
                cmd_out = Some(combined);
            }

            Ok(with_refresh_verdict(json!({
                "ok": true,
                "branch": branch,
                "worktree_path": worktree_path,
                "cache_shared": share_cache,
                "devmap_seeded": devmap_seeded,
                "devmap_refresh": devmap_refresh,
                "zero_copy_devmap": zero_copy_devmap,
                "zero_copy_refused": zero_copy_refused,
                "sparse_cone": sparse_cone,
                "lane_claim": lane_claim,
                "preflight": preflight,
                "command_output": cmd_out,
                "hook_notice": hook_notice,
            })))
        }
        Subcommand::Switch {
            repo,
            branch,
            create,
            base,
            zero_copy,
            devmap_mode,
            files,
            symbols,
            task_id,
            require_preflight,
            force,
            override_reason,
        } => {
            let trusted =
                TrustedRepoRoot::require(Path::new(&repo)).map_err(CommandError::into_message)?;
            let worktrees = list_worktrees(&repo).map_err(CommandError::into_message)?;
            if let Some(wt) = worktrees
                .iter()
                .find(|w| w.branch.as_deref() == Some(branch.as_str()))
            {
                let wt_path = Path::new(&wt.path);
                let devmap_seeded = devmap_query::paths::store_path(wt_path).is_file()
                    || devmap_query::paths::stack_lease_path(wt_path).is_file();
                return Ok(json!({
                    "ok": true,
                    "branch": branch,
                    "worktree_path": wt.path,
                    "created": false,
                    "devmap_seeded": devmap_seeded,
                }));
            }
            if create {
                let preflight = match LaunchCoordinator::for_repo(&repo).check_new_worktree(
                    &trusted,
                    NewWorktreeCheck {
                        repo_path: repo.clone(),
                        branch: branch.clone(),
                        files,
                        symbols,
                        task_id,
                        sparse_paths: Vec::new(),
                        agent_id: None,
                        session_id: None,
                        required: require_preflight,
                        force,
                        override_reason,
                        caller: "cli.waylode_worktree.switch".to_string(),
                    },
                ) {
                    Ok(preflight) => preflight,
                    Err(refusal) => return Ok(preflight_refusal_json(&repo, &branch, refusal)),
                };
                let effective_mode = CliDevmapMode::resolve(zero_copy, devmap_mode);
                let created = create_worktree(&NewWorktree {
                    repo: &repo,
                    branch: &branch,
                    base: base.as_deref(),
                    target: None,
                    contents: Contents::Seeded {
                        share_caches: true,
                        devmap: effective_mode.to_engine_mode(),
                    },
                    caller: HookCaller::Agent,
                })
                .map_err(CommandError::into_message)?;
                let provisioned = matches!(created.devmap, DevmapOutcome::Provisioned { .. });
                let refresh = (provisioned && effective_mode == CliDevmapMode::Copy)
                    .then(|| refresh_seeded_inline(&created.path));
                let devmap_seeded = provisioned && refresh.as_ref().is_none_or(|r| r.current);
                return Ok(with_refresh_verdict(json!({
                    "ok": true,
                    "branch": branch,
                    "worktree_path": created.path,
                    "created": true,
                    "preflight": preflight,
                    "devmap_seeded": devmap_seeded,
                    "devmap_refresh": refresh.map(|r| r.report),
                    "hook_notice": created.hook_notice,
                })));
            }
            Err(format!("worktree for branch {branch:?} does not exist"))
        }
        Subcommand::Preflight {
            repo,
            checkout,
            branch,
            files,
            symbols,
            isolate,
            prompt,
            task_id,
        } => {
            let coordinator = LaunchCoordinator::for_repo(&repo);
            let extra_text = prompt
                .filter(|p| !p.trim().is_empty())
                .into_iter()
                .collect();
            let target_label = branch.clone().unwrap_or_else(|| repo.clone());
            let gate_req = LaunchGateRequest {
                preflight: LaunchPreflightRequest {
                    repo_path: repo.clone(),
                    checkout_path: checkout,
                    target_branch: branch,
                    candidate_files: files,
                    candidate_symbols: symbols,
                    candidate_file_symbols: BTreeMap::new(),
                    scope_source: PreflightScopeSource::default(),
                    exclude_agent_id: None,
                    exclude_session_id: None,
                    exclude_run_id: None,
                    isolate_worktree: isolate,
                },
                task_id,
                task_title: None,
                task_description: None,
                extra_text,
                override_conflicts: false,
                override_reason: None,
                caller: "cli.waylode_worktree.preflight".to_string(),
                target_label,
            };
            let verdict = coordinator
                .evaluate_launch(gate_req)
                .map_err(CommandError::into_message)?;
            let collision = verdict.blocked;
            let incomplete = !verdict.ok && !verdict.blocked;
            let mut val = serde_json::to_value(&verdict)
                .map_err(|e| format!("serialize preflight verdict: {e}"))?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("collision".to_string(), json!(collision));
                obj.insert("incomplete".to_string(), json!(incomplete));
            }
            Ok(val)
        }
        Subcommand::PlanWave {
            repo,
            max_batch_size,
            candidates_file,
            candidates_json,
        } => {
            let raw_json = if let Some(inline) = candidates_json {
                inline
            } else if let Some(path) = candidates_file {
                if path == "-" {
                    use std::io::Read as _;
                    let mut buf = String::new();
                    io::stdin()
                        .read_to_string(&mut buf)
                        .map_err(|e| format!("failed to read candidates from stdin: {e}"))?;
                    buf
                } else {
                    std::fs::read_to_string(&path)
                        .map_err(|e| format!("failed to read candidates file {path:?}: {e}"))?
                }
            } else {
                "[]".to_string()
            };
            let candidates: Vec<WaveBatchCandidate> = serde_json::from_str(&raw_json)
                .map_err(|e| format!("invalid candidates JSON: {e}"))?;
            if candidates.len() > MAX_WAVE_PLANNER_CANDIDATES {
                return Err(format!(
                    "plan-wave accepts at most {MAX_WAVE_PLANNER_CANDIDATES} candidates (got {})",
                    candidates.len()
                ));
            }
            let req = WaveBatchPlanRequest {
                repo_path: repo,
                max_batch_size,
                candidates,
            };
            let plan = plan_wave_batch(&req).map_err(CommandError::into_message)?;
            let mut val = serde_json::to_value(&plan)
                .map_err(|e| format!("serialize wave batch plan: {e}"))?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("ok".to_string(), json!(true));
            }
            Ok(val)
        }
        Subcommand::Isolate {
            repo,
            worktree,
            zero_copy,
            devmap_mode,
            include_venv,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &worktree).map_err(CommandError::into_message)?;
            waylode_lib::harness::guard_command(&repo, &["git", "worktree", "list"])?;
            let selection = CacheSelection {
                include_virtualenvs: include_venv,
                ..CacheSelection::for_new_worktree()
            };
            let effective_mode = CliDevmapMode::resolve(zero_copy, devmap_mode);
            let anchor = &family.anchor;
            let target = &family.worktree;
            let (cache_res, devmap_res) = std::thread::scope(|scope| {
                // New threads start in the process default (background); both
                // are part of the command the user asked for.
                let c = scope.spawn(waylode_lib::engine::process::carry_admission(|| {
                    clone_ignored_caches(anchor, target, &selection)
                }));
                let d = scope.spawn(waylode_lib::engine::process::carry_admission(|| {
                    match effective_mode {
                        CliDevmapMode::Stacked => {
                            provision_worktree_devmap_zero_copy(anchor, target).map(Some)
                        }
                        CliDevmapMode::Copy => provision_worktree_devmap(anchor, target).map(Some),
                        CliDevmapMode::None => Ok(None),
                    }
                }));
                let cr = c
                    .join()
                    .unwrap_or_else(|_| Err(CommandError::plain("cache clone worker panicked")));
                let dr = d.join().unwrap_or_else(|_| {
                    Err(CommandError::plain("devmap provision worker panicked"))
                });
                (cr, dr)
            });
            let report = cache_res.map_err(CommandError::into_message)?;
            let caches_cloned: Vec<String> = report
                .copied
                .iter()
                .filter_map(|r| {
                    let dst = Path::new(&r.destination);
                    dst.strip_prefix(target)
                        .ok()
                        .and_then(|rel| rel.to_str())
                        .or_else(|| dst.file_name().and_then(|n| n.to_str()))
                        .map(str::to_owned)
                })
                .collect();
            let (devmap_seeded, devmap_mode_label) = match devmap_res {
                Ok(None) => (false, "none".to_string()),
                Ok(Some(p)) => {
                    let mode = if !p.seeded {
                        p.reason.unwrap_or_else(|| "not_seeded".to_string())
                    } else if p.zero_copy_base_ref {
                        "zero_copy_base_ref".to_string()
                    } else if p.used_online_backup {
                        "online_backup".to_string()
                    } else if p.is_cow {
                        "cow_clone".to_string()
                    } else {
                        "byte_copy".to_string()
                    };
                    (p.seeded, mode)
                }
                Err(e) => (false, format!("failed: {}", e.message())),
            };
            let refresh = (devmap_seeded && effective_mode == CliDevmapMode::Copy)
                .then(|| refresh_seeded_inline(&target.to_string_lossy()));
            let devmap_seeded = devmap_seeded && refresh.as_ref().is_none_or(|r| r.current);
            let overlay_dirty = if effective_mode == CliDevmapMode::None {
                0
            } else {
                target
                    .to_str()
                    .and_then(|s| sync_worktree_overlay(s).ok())
                    .map(|r| r.modified_files + r.tombstoned_files)
                    .unwrap_or(0)
            };
            Ok(with_refresh_verdict(json!({
                "ok": true,
                "worktree_path": worktree,
                "caches_cloned": caches_cloned,
                "cache_error": report.error(),
                "devmap_seeded": devmap_seeded,
                "devmap_refresh": refresh.map(|r| r.report),
                "devmap_mode": devmap_mode_label,
                "overlay_dirty_files": overlay_dirty,
            })))
        }
        Subcommand::CompileOverlay { worktree } => {
            waylode_lib::repository_trust::require(Path::new(&worktree))
                .map_err(CommandError::into_message)?;
            let report = sync_worktree_overlay(&worktree).map_err(CommandError::into_message)?;
            let stack_lease = devmap_query::stacked::StackLease::read_from(
                &devmap_query::paths::stack_lease_path(Path::new(&worktree)),
            )
            .ok();
            Ok(json!({
                "ok": true,
                "worktree_path": worktree,
                "zero_copy_base_ref": stack_lease,
                "report": report,
            }))
        }
        Subcommand::ExpandCone { repo, paths } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let cone_dirs = expand_sparse_cone_with_devmap(&family.anchor, &paths)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "anchor": family.anchor,
                "requested_paths": paths,
                "materialized_cone_dirs": cone_dirs,
            }))
        }
        Subcommand::Status { repo } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let worktrees = list_worktrees(&repo).map_err(CommandError::into_message)?;
            let lanes = list_lanes(&repo).map_err(CommandError::into_message)?;
            let mut wt_rows = Vec::with_capacity(worktrees.len());
            for wt in &worktrees {
                let wt_path = Path::new(&wt.path);
                let has_local_store = devmap_query::paths::store_path(wt_path).is_file();
                let stack_lease = devmap_query::stacked::StackLease::read_from(
                    &devmap_query::paths::stack_lease_path(wt_path),
                )
                .ok();
                // The lease names its donor itself since the base moved into
                // the lane (lease format 2); the shared manifest it used to
                // point at is no longer the place to ask.
                let zero_copy_anchor = stack_lease
                    .as_ref()
                    .map(|lease| lease.source_repo_root.clone());
                let devmap_mode = if stack_lease.is_some() {
                    "zero_copy_base_ref"
                } else if has_local_store {
                    "local_store"
                } else {
                    "none"
                };
                let overlay_summary = load_worktree_overlay(&wt.path).ok().flatten().map(|ov| {
                    json!({
                        "generation_id": ov.generation,
                        "modified_files": ov.modified_files.len(),
                        "tombstoned_files": ov.tombstoned_files.len(),
                        "dirty_csr_nodes": ov.dirty_nodes.len(),
                    })
                });
                let user_dirty = if wt.is_bare {
                    None
                } else {
                    user_changed_paths(&wt.path)
                        .ok()
                        .map(|(paths, _)| paths.len())
                };
                wt_rows.push(json!({
                    "path": wt.path,
                    "branch": wt.branch,
                    "head": wt.head,
                    "is_main": wt.is_main,
                    "devmap_mode": devmap_mode,
                    "zero_copy_anchor": zero_copy_anchor,
                    "overlay": overlay_summary,
                    "user_dirty_files": user_dirty,
                }));
            }
            Ok(json!({
                "ok": true,
                "worktrees": wt_rows,
                "active_lanes": lanes,
            }))
        }
        Subcommand::Claim {
            repo,
            agent,
            branch,
            worktree,
            sparse,
            files,
            symbols,
            file_symbols,
            fail_on_conflict,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let (claim, claim_conflicts) = register_or_update_lane_with_file_symbols(
                &repo,
                &agent,
                &branch,
                worktree.as_deref(),
                &sparse,
                &files,
                &symbols,
                &file_symbols,
            )
            .map_err(CommandError::into_message)?;
            if fail_on_conflict && !claim_conflicts.is_empty() {
                let summary = format_claim_conflicts_error(&claim_conflicts);
                return Ok(json!({
                    "ok": false,
                    "collision": true,
                    "error": summary,
                    "claim": claim,
                    "claim_conflicts": claim_conflicts,
                }));
            }
            Ok(json!({
                "ok": true,
                "claim": claim,
                "claim_conflicts": claim_conflicts,
            }))
        }
        Subcommand::Release { repo, agent } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let released = release_lane(&repo, &agent).map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "agent_id": agent,
                "released": released,
            }))
        }
        Subcommand::MsgSend {
            repo,
            from,
            to,
            kind,
            body,
            branch,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let message = post_message(
                &repo,
                MessageOrigin::Agent,
                &from,
                to.as_deref(),
                &kind,
                &body,
                branch.as_deref(),
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "message": message,
            }))
        }
        Subcommand::MsgInbox {
            repo,
            agent,
            since_seq,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let inbox = read_messages(&repo, agent.as_deref(), since_seq)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "inbox": inbox,
            }))
        }
        Subcommand::Radar {
            repo,
            branch,
            peer_refs,
            fail_on,
            fail_on_incomplete,
            publish,
            publish_target,
            head_sha,
            check_name,
            details_url,
        } => {
            // The scan is strictly read-only Git + quarantined merge-tree
            // (matching `validate_repo_git_safe` in `agent_bus.rs`), so inert
            // admission lets unapproved CI checkouts run it without running
            // repo code. `--publish` writes a GitHub check run on the
            // repository's behalf, so it needs a person's approval.
            // `--peer-ref` needs one too (the scan asks again itself).
            if publish || !peer_refs.is_empty() {
                waylode_lib::repository_trust::require(Path::new(&repo))
                    .map_err(CommandError::into_message)?;
            } else {
                waylode_lib::repository_trust::require_git_safe(Path::new(&repo))
                    .map_err(CommandError::into_message)?;
            }
            let mut radar = scan_parallel_agent_radar_with_peer_refs(&repo, &peer_refs)
                .map_err(CommandError::into_message)?;
            if let Some(branch_filter) = branch.as_deref() {
                filter_radar_for_branch(&mut radar, branch_filter, Some(Path::new(&repo)));
            }
            radar.gate_verdict = compute_radar_gate_verdict(&radar, &fail_on, fail_on_incomplete);
            let mut value = evaluate_radar_gate(&radar, &fail_on, fail_on_incomplete);
            if publish {
                let publish_result = publish_radar_report_for_cli(
                    &repo,
                    &radar,
                    publish_target,
                    head_sha.as_deref(),
                    check_name.as_deref(),
                    details_url.as_deref(),
                    fail_on_incomplete,
                );
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("publish".to_string(), publish_result);
                }
            }
            Ok(value)
        }
        Subcommand::RadarPublish {
            report,
            repo_slug,
            head_sha,
            publish_target,
            check_name,
            details_url,
            fail_on_incomplete,
            dry_run,
        } => {
            // Repo-free publisher: never opens a local repository path or reads
            // `.git/config`, so untrusted PR checkouts cannot redirect publishing
            // to a forged remote URL.
            let remote = parse_github_repo_slug(&repo_slug).map_err(CommandError::into_message)?;
            let radar = load_radar_report_from_file(Path::new(&report))?;
            let options = build_cli_radar_check_options(
                check_name.as_deref(),
                details_url.as_deref(),
                fail_on_incomplete,
            );
            if dry_run {
                return format_radar_publish_dry_run(
                    &remote,
                    &head_sha,
                    &radar,
                    publish_target,
                    &options,
                );
            }
            publish_radar_report_for_remote_cli(
                &remote,
                &head_sha,
                &radar,
                publish_target,
                &options,
            )
        }
        Subcommand::Verify {
            repo,
            branch,
            target,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let target_branch = match target {
                Some(t) => t,
                None => compute_default_base(&family.anchor)
                    .checked()
                    .ok()
                    .and_then(|d| d.base.map(|(n, _)| n))
                    .unwrap_or_else(|| "main".to_string()),
            };
            let result = verify_branch_integration(&family.anchor, &branch, &target_branch)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "verification": result,
            }))
        }
        Subcommand::Merge {
            repo,
            source,
            target,
            squash,
            message,
            remove_wt,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let res = merge_worktree_pipeline(
                &repo,
                &source,
                target.as_deref(),
                squash,
                message.as_deref(),
                remove_wt,
            )
            .map_err(CommandError::into_message)?;
            let mut answer = serde_json::to_value(&res).map_err(|e| e.to_string())?;
            if let Some(said) = worktree_stays(&res) {
                answer["worktree_stays"] = json!(said);
            }
            Ok(answer)
        }
        Subcommand::Prune {
            repo,
            branch,
            dry_run,
            force,
            reap,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let anchor = family.anchor;
            let default_base = compute_default_base(&anchor)
                .checked()
                .ok()
                .and_then(|d| d.base.map(|(n, _)| n))
                .unwrap_or_else(|| "main".to_string());
            let worktrees = list_worktrees(&repo).map_err(CommandError::into_message)?;
            let mut pruned = Vec::new();
            let mut reaped_pids = Vec::new();
            // One that cannot go, because a program has it open, is no reason to
            // leave the others.
            let mut kept = Vec::new();
            // What a pre_remove hook that did not run or finish left to say.
            let mut hook_notes = Vec::new();

            for wt in worktrees {
                if wt.is_main {
                    continue;
                }
                if let Some(ref only_branch) = branch {
                    if wt.branch.as_deref() != Some(only_branch.as_str()) {
                        continue;
                    }
                }
                let mut prunable = force;
                if !prunable {
                    let is_clean =
                        user_changed_paths(&wt.path).is_ok_and(|(dirty, _)| dirty.is_empty());
                    if is_clean {
                        if let Some(br) = wt.branch.as_deref() {
                            if let Ok(verif) = verify_branch_integration(&anchor, br, &default_base)
                            {
                                prunable = verif.is_integrated;
                            }
                        }
                    }
                }
                if prunable {
                    let remove_argv = remove_worktree_argv(&wt.path, force);
                    let remove_refs: Vec<&str> = remove_argv.iter().map(String::as_str).collect();
                    let instead = if force {
                        FORCED_PRUNE_IN_APP
                    } else {
                        REMOVE_IN_APP
                    };
                    waylode_lib::harness::guard_command(&repo, &remove_refs)
                        .map_err(|refusal| say_what_instead(refusal, instead))?;
                    if reap {
                        let r = reap_processes_in_dir(Path::new(&wt.path), dry_run)
                            .map_err(CommandError::into_message)?;
                        reaped_pids.extend(r.pids_terminated);
                    }
                    if dry_run {
                        pruned.push(wt.path);
                    } else {
                        match remove_worktree(&repo, &wt.path, force, HookCaller::Agent) {
                            Ok(removal) => {
                                if let Some(said) = removal.hook_error.or(removal.hook_notice) {
                                    hook_notes.push(json!({"path": wt.path, "note": said}));
                                }
                                pruned.push(wt.path);
                            }
                            Err(why) => {
                                kept.push(json!({"path": wt.path, "reason": why.into_message()}))
                            }
                        }
                    }
                }
            }
            if !dry_run {
                let _ = prune_worktree(&repo);
            }
            let error = (!kept.is_empty()).then(|| {
                let reasons: Vec<&str> = kept.iter().filter_map(|k| k["reason"].as_str()).collect();
                format!("could not remove {}: {}", kept.len(), reasons.join("; "))
            });
            Ok(json!({
                "ok": kept.is_empty(),
                "error": error,
                "dry_run": dry_run,
                "pruned_worktrees": pruned,
                "kept_worktrees": kept,
                "hook_notes": hook_notes,
                "reaped_pids": reaped_pids,
            }))
        }
        Subcommand::Build {
            repo,
            worktree,
            rustc_wrapper,
            cargo_args,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let wt_lookup = worktree.as_deref().unwrap_or(&repo);
            let family =
                resolve_worktree_family(&repo, wt_lookup).map_err(CommandError::into_message)?;
            let wt_str = family
                .worktree
                .to_str()
                .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;

            let mut guard_argv = Vec::with_capacity(cargo_args.len() + 1);
            guard_argv.push("cargo");
            for arg in &cargo_args {
                guard_argv.push(arg.as_str());
            }
            waylode_lib::harness::guard_command(wt_str, &guard_argv)?;

            let cache_dir = resolve_build_cache_dir(&family.worktree)?;
            let cache_dir_str = cache_dir
                .to_str()
                .ok_or_else(|| "build cache path is not valid UTF-8".to_string())?;

            let explicit_wrapper = rustc_wrapper.is_some();
            let wrapper_path = match rustc_wrapper {
                Some(explicit) => PathBuf::from(explicit),
                None => resolve_waylode_rustc_bin()?,
            };
            if !wrapper_path.is_file() {
                return Err(format!(
                    "waylode-rustc wrapper does not exist at {}",
                    wrapper_path.display()
                ));
            }
            let wrapper_str = wrapper_path
                .to_str()
                .ok_or_else(|| "rustc wrapper path is not valid UTF-8".to_string())?;

            let before = inspect_or_prune_cache(&cache_dir, false, None)?;

            let cargo_arg_refs: Vec<&str> = cargo_args.iter().map(String::as_str).collect();
            let pnpm_store_dir =
                waylode_lib::storage::hygiene::resolve_shared_tool_cache_dir("pnpm");
            let uv_cache_dir = waylode_lib::storage::hygiene::resolve_shared_tool_cache_dir("uv");
            let mut env_pairs = build_command_env(
                |key| std::env::var(key).ok(),
                &family.worktree,
                &wrapper_path,
                explicit_wrapper,
                &cache_dir,
                pnpm_store_dir.as_deref(),
                uv_cache_dir.as_deref(),
            );
            for inherited_key in [
                "RUSTUP_HOME",
                "CARGO_HOME",
                "RUSTUP_TOOLCHAIN",
                "CARGO_TARGET_DIR",
                "CARGO_BUILD_JOBS",
                "CARGO_TERM_COLOR",
                "CARGO_NET_OFFLINE",
                "RUSTFLAGS",
                "CARGO_ENCODED_RUSTFLAGS",
                "CC",
                "CXX",
                "AR",
                "SDKROOT",
                "DEVELOPER_DIR",
                "MACOSX_DEPLOYMENT_TARGET",
                "PKG_CONFIG_PATH",
                "LIBCLANG_PATH",
            ] {
                if let Ok(val) = std::env::var(inherited_key) {
                    if !val.trim().is_empty() {
                        env_pairs.push((inherited_key, val));
                    }
                }
            }
            let extra_env: Vec<(&str, &str)> =
                env_pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();

            let output = capture_command(
                "cargo",
                &cargo_arg_refs,
                Some(&family.worktree),
                Duration::from_secs(900),
                &extra_env,
            )
            .map_err(CommandError::into_message)?;

            let after = inspect_or_prune_cache(&cache_dir, false, None)?;
            let stdout = output.stdout_text();
            let stderr = output.stderr_text();
            if !output.success {
                let mut combined = stdout;
                if !stderr.is_empty() {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str(&stderr);
                }
                return Err(format!(
                    "cargo {:?} exited with status {}: {}",
                    cargo_args,
                    output.status_code,
                    combined.trim()
                ));
            }

            Ok(json!({
                "ok": true,
                "worktree_path": wt_str,
                "cache_dir": cache_dir_str,
                "rustc_wrapper": wrapper_str,
                "cargo_args": cargo_args,
                "delta_hits": after.counters.hits.saturating_sub(before.counters.hits),
                "delta_zero_copy_hits": after.counters.zero_copy_hits.saturating_sub(before.counters.zero_copy_hits),
                "delta_misses": after.counters.misses.saturating_sub(before.counters.misses),
                "delta_stage2_invalidations": after.counters.stage2_invalidations.saturating_sub(before.counters.stage2_invalidations),
                "delta_bytes_saved": after.counters.bytes_saved.saturating_sub(before.counters.bytes_saved),
                "cache_counters": after.counters,
                "blob_count": after.blob_count,
                "total_blob_bytes": after.total_blob_bytes,
                "stdout": stdout,
                "stderr": stderr,
            }))
        }
        Subcommand::CacheStats {
            repo,
            prune,
            max_bytes,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let cache_dir = resolve_build_cache_dir(&family.worktree)?;
            let report = inspect_or_prune_cache(&cache_dir, prune, max_bytes)?;
            Ok(json!({
                "ok": true,
                "report": report,
            }))
        }
        Subcommand::Campaign(camp) => {
            let CampaignArgs {
                repo,
                action,
                lane,
                role,
                mode,
                files,
                dirs,
                kind,
                body,
                base_oid,
                new_oid,
                proposal_id,
                verified,
            } = *camp;
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let cache_dir = resolve_repo_build_cache_dir(&family.worktree)?;
            let state_path = cache_dir
                .parent()
                .ok_or_else(|| "cannot resolve <git-common-dir>/gitpulse directory".to_string())?
                .join("campaign.json");
            match action.trim().to_ascii_lowercase().as_str() {
                "init" => {
                    let existing =
                        audit_repo_campaign(&repo, None, None).map_err(CommandError::into_message)?;
                    if existing.initialized {
                        return Err(format!(
                            "campaign state is already initialized at {} (refusing to overwrite active campaign)",
                            existing.state_path
                        ));
                    }
                    let rev = base_oid.as_deref().unwrap_or("HEAD");
                    if rev.is_empty() || rev.starts_with('-') {
                        return Err(format!("invalid --base-oid revision {rev:?}"));
                    }
                    let spec = format!("{rev}^{{commit}}");
                    let out = capture_command(
                        "git",
                        &["rev-parse", "--verify", &spec],
                        Some(&family.anchor),
                        Duration::from_secs(5),
                        &[],
                    )
                    .map_err(CommandError::into_message)?;
                    if !out.success {
                        return Err(format!(
                            "cannot resolve {rev} on primary worktree for campaign init: {}",
                            out.stderr_text().trim()
                        ));
                    }
                    let genesis = out.stdout_text().trim().to_string();
                    let ctrl = CampaignController::try_new(&genesis)
                        .map_err(|e| format!("campaign init rejected: {e:?}"))?;
                    ctrl.save_verified_atomic(&state_path)?;
                    Ok(json!({
                        "ok": true,
                        "state_path": state_path,
                        "genesis_oid": ctrl.genesis_oid(),
                        "target_oid": ctrl.target_oid(),
                    }))
                }
                "status" | "audit" => {
                    let report =
                        audit_repo_campaign(&repo, None, None).map_err(CommandError::into_message)?;
                    if !report.initialized {
                        return Err(format!(
                            "campaign state does not exist at {}",
                            report.state_path
                        ));
                    }
                    if !report.ok {
                        return Err(report.verification_error.unwrap_or_else(|| {
                            "campaign audit failed invariant or HEAD parity check".to_string()
                        }));
                    }
                    serde_json::to_value(report)
                        .map_err(|e| format!("cannot serialize campaign audit report: {e}"))
                }
                "register-lane" => {
                    let lane_id = require_flag(lane, "--lane", "campaign register-lane")?;
                    let lane_role = role.ok_or_else(|| {
                        "campaign register-lane requires --role <worker|integrator>".to_string()
                    })?;
                    let mut ctrl = CampaignController::load_verified(&state_path)?;
                    ctrl.register_lane(&lane_id, lane_role)
                        .map_err(|e| format!("register-lane failed: {e:?}"))?;
                    ctrl.save_verified_atomic(&state_path)?;
                    Ok(json!({ "ok": true, "lane": lane_id, "role": lane_role }))
                }
                "acquire-lease" => {
                    let lane_id = require_flag(lane, "--lane", "campaign acquire-lease")?;
                    let lease_mode = mode.unwrap_or(LeaseMode::Write);
                    let mut scopes = Vec::with_capacity(files.len() + dirs.len());
                    for f in &files {
                        scopes.push(
                            LeaseScope::file(f)
                                .map_err(|e| format!("invalid --files scope {f:?}: {e:?}"))?,
                        );
                    }
                    for d in &dirs {
                        scopes.push(
                            LeaseScope::dir(d)
                                .map_err(|e| format!("invalid --dirs scope {d:?}: {e:?}"))?,
                        );
                    }
                    let mut ctrl = CampaignController::load_verified(&state_path)?;
                    ctrl.acquire_leases(&lane_id, lease_mode, scopes)
                        .map_err(|e| format!("acquire-lease failed: {e:?}"))?;
                    ctrl.save_verified_atomic(&state_path)?;
                    Ok(json!({
                        "ok": true,
                        "lane": lane_id,
                        "active_leases": ctrl.active_leases(),
                    }))
                }
                "release-lease" => {
                    let lane_id = require_flag(lane, "--lane", "campaign release-lease")?;
                    let mut ctrl = CampaignController::load_verified(&state_path)?;
                    let released = ctrl
                        .release_lane_leases(&lane_id)
                        .map_err(|e| format!("release-lease failed: {e:?}"))?;
                    ctrl.save_verified_atomic(&state_path)?;
                    Ok(json!({ "ok": true, "lane": lane_id, "released": released }))
                }
                "bulletin" => {
                    let lane_id = require_flag(lane, "--lane", "campaign bulletin")?;
                    let msg_kind = require_flag(kind, "--kind", "campaign bulletin")?;
                    let msg_body = require_flag(body, "--body", "campaign bulletin")?;
                    let mut ctrl = CampaignController::load_verified(&state_path)?;
                    let entry = ctrl
                        .post_bulletin(&lane_id, &msg_kind, &msg_body)
                        .map_err(|e| format!("bulletin append failed: {e:?}"))?;
                    ctrl.save_verified_atomic(&state_path)?;
                    Ok(json!({ "ok": true, "entry": entry }))
                }
                "stage" => {
                    let lane_id = require_flag(lane, "--lane", "campaign stage")?;
                    let base = require_flag(base_oid, "--base-oid", "campaign stage")?;
                    let raw_refs: Vec<&str> = files.iter().map(String::as_str).collect();
                    let mut ctrl = CampaignController::load_verified(&state_path)?;
                    let pid = ctrl
                        .stage_proposal(&lane_id, &base, &raw_refs)
                        .map_err(|e| format!("stage proposal failed: {e:?}"))?;
                    ctrl.save_verified_atomic(&state_path)?;
                    Ok(json!({ "ok": true, "proposal_id": pid, "target_oid": ctrl.target_oid() }))
                }
                "integrate" => {
                    let lane_id = require_flag(lane, "--lane", "campaign integrate")?;
                    let pid = proposal_id
                        .ok_or_else(|| "campaign integrate requires --proposal-id".to_string())?;
                    let parent = require_flag(base_oid, "--base-oid", "campaign integrate")?;
                    let next = require_flag(new_oid, "--new-oid", "campaign integrate")?;
                    let mut ctrl = CampaignController::load_verified(&state_path)?;
                    let rec = ctrl
                        .commit_target_branch(&lane_id, pid, &parent, &next, verified)
                        .map_err(|e| format!("integrate failed: {e:?}"))?;
                    ctrl.save_verified_atomic(&state_path)?;
                    Ok(json!({ "ok": true, "commit": rec, "target_oid": ctrl.target_oid() }))
                }
                other => Err(format!(
                    "unknown campaign --action {other:?} (expected init, status, audit, register-lane, acquire-lease, release-lease, bulletin, stage, or integrate)"
                )),
            }
        }
        Subcommand::LandBatch {
            repo,
            branches,
            target,
            squash,
            message,
            verify_in_scratch,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let anchor = family.anchor;
            let anchor_str = anchor
                .to_str()
                .ok_or_else(|| "repository anchor path is not valid UTF-8".to_string())?;
            let target_branch = match target {
                Some(t) => t,
                None => compute_default_base(&anchor)
                    .checked()
                    .ok()
                    .and_then(|d| d.base.map(|(n, _)| n))
                    .unwrap_or_else(|| "main".to_string()),
            };
            waylode_lib::engine::git_writer::validate_ref_name(&target_branch)
                .map_err(CommandError::into_message)?;

            let target_ref = format!("refs/heads/{target_branch}");
            let before_oid = waylode_lib::engine::git_cli::git_text(
                &anchor,
                &["rev-parse", "--verify", &target_ref],
            )
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

            let merge_flag = if squash { "--squash" } else { "--no-edit" };
            let mut outcomes: Vec<Option<Value>> = vec![None; branches.len()];
            let mut queued_indices = Vec::new();
            let mut requests = Vec::new();

            for (idx, branch) in branches.iter().enumerate() {
                if waylode_lib::engine::git_writer::validate_ref_name(branch).is_err() {
                    outcomes[idx] = Some(json!({
                        "branch": branch,
                        "ok": false,
                        "error_code": "invalid_argument",
                        "error": format!("invalid branch name {branch:?}"),
                    }));
                    continue;
                }
                if branch == &target_branch {
                    outcomes[idx] = Some(json!({
                        "branch": branch,
                        "ok": false,
                        "error_code": "invalid_argument",
                        "error": format!("cannot land branch {branch:?} onto itself"),
                    }));
                    continue;
                }
                waylode_lib::harness::guard_command(
                    anchor_str,
                    &["git", "merge", merge_flag, branch],
                )
                .map_err(|refusal| say_what_instead(refusal, LAND_IN_APP))?;

                let rev_spec = format!("refs/heads/{branch}^{{commit}}");
                let source_oid = match waylode_lib::engine::git_cli::git_text(
                    &anchor,
                    &["rev-parse", "--verify", &rev_spec],
                ) {
                    Ok(oid) => oid.trim().to_string(),
                    Err(err) => {
                        outcomes[idx] = Some(json!({
                            "branch": branch,
                            "ok": false,
                            "error_code": "invalid_argument",
                            "error": err.into_message(),
                        }));
                        continue;
                    }
                };

                let mut req = waylode_lib::engine::land_queue::LandRequest::new(
                    &anchor,
                    branch,
                    &target_branch,
                    &source_oid,
                );
                req.squash = squash;
                req.commit_message = message.clone();
                req.verify_in_scratch = verify_in_scratch;
                queued_indices.push(idx);
                requests.push(req);
            }

            if !requests.is_empty() {
                let results = waylode_lib::engine::land_queue::global_land_queue()
                    .submit_batch_static(requests);
                for (idx, res) in queued_indices.into_iter().zip(results) {
                    outcomes[idx] = Some(match res {
                        Ok(landed) if landed.reverted_by.is_some() => json!({
                            "branch": landed.branch,
                            "ok": false,
                            "already_landed": landed.already_landed,
                            "reverted_by": landed.reverted_by,
                            "source_oid": landed.source_oid,
                            "landed_oid": landed.landed_oid,
                            "batch_tip": landed.batch_tip,
                            "error_code": "refused",
                            "error": format!(
                                "{} already landed on {} as {} (AlreadyLanded), but that landing was reverted by {}",
                                landed.branch,
                                landed.target_branch,
                                landed.landed_oid,
                                landed.reverted_by.as_deref().unwrap_or("")
                            ),
                        }),
                        Ok(landed) => json!({
                            "branch": landed.branch,
                            "ok": true,
                            "already_landed": landed.already_landed,
                            "reverted_by": landed.reverted_by,
                            "source_oid": landed.source_oid,
                            "landed_oid": landed.landed_oid,
                            "batch_tip": landed.batch_tip,
                            "checkout_advanced": landed.checkout_advanced,
                            "checkout_note": landed.checkout_note,
                            "green_ref_note": landed.green_ref_note,
                            "would_refuse": landed.would_refuse,
                        }),
                        Err(err) => {
                            let (code, paths) = match &err {
                                waylode_lib::engine::land_queue::LandError::Conflict {
                                    paths,
                                    ..
                                } => ("conflict", paths.clone()),
                                waylode_lib::engine::land_queue::LandError::PermissionDenied {
                                    ..
                                } => ("permission_denied", Vec::new()),
                                waylode_lib::engine::land_queue::LandError::InvalidArgument {
                                    ..
                                } => ("invalid_argument", Vec::new()),
                                waylode_lib::engine::land_queue::LandError::Held { .. } => {
                                    ("held", Vec::new())
                                }
                                waylode_lib::engine::land_queue::LandError::CommitHooks {
                                    ..
                                } => ("commit_hooks", Vec::new()),
                                waylode_lib::engine::land_queue::LandError::Rejected { .. } => {
                                    ("rejected", Vec::new())
                                }
                                waylode_lib::engine::land_queue::LandError::CasExhausted {
                                    ..
                                } => ("cas_exhausted", Vec::new()),
                                waylode_lib::engine::land_queue::LandError::Canceled => {
                                    ("canceled", Vec::new())
                                }
                                waylode_lib::engine::land_queue::LandError::Failed { .. } => {
                                    ("failed", Vec::new())
                                }
                            };
                            json!({
                                "branch": branches[idx],
                                "ok": false,
                                "error_code": code,
                                "error": err.to_string(),
                                "conflict_paths": paths,
                            })
                        }
                    });
                }
            }

            let after_oid = waylode_lib::engine::git_cli::git_text(
                &anchor,
                &["rev-parse", "--verify", &target_ref],
            )
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

            let final_outcomes: Vec<Value> = outcomes
                .into_iter()
                .enumerate()
                .map(|(idx, o)| {
                    o.unwrap_or_else(|| {
                        json!({
                            "branch": branches[idx],
                            "ok": false,
                            "error_code": "failed",
                            "error": "lane produced no outcome",
                        })
                    })
                })
                .collect();
            let succeeded = final_outcomes
                .iter()
                .filter(|v| v["ok"] == json!(true))
                .count();
            let failed = final_outcomes.len().saturating_sub(succeeded);
            let refused = final_outcomes.iter().any(|v| {
                v["error"]
                    .as_str()
                    .is_some_and(|e| e.contains(REFUSED_BY_MANVI))
            });
            let mut payload = json!({
                "ok": failed == 0,
                "target_branch": target_branch,
                "before_oid": before_oid,
                "after_oid": after_oid,
                "total": final_outcomes.len(),
                "succeeded": succeeded,
                "failed": failed,
                "outcomes": final_outcomes,
            });
            if failed > 0 {
                payload["error"] = json!(format!(
                    "{failed} of {} branch(es) failed to land onto {target_branch}{}",
                    final_outcomes.len(),
                    if refused {
                        format!(". {LAND_IN_APP}")
                    } else {
                        String::new()
                    }
                ));
            }
            Ok(payload)
        }
        Subcommand::Proposals(args) => {
            let ProposalsArgs {
                repo,
                action,
                branch,
                target_branch,
                source_oid,
                ref_name,
                include_blobs,
                resolutions_json,
                resolutions_file,
                tree_oid,
                expected_proposal_commit_oid,
                expected_target_tip_oid,
                resolver,
                requested_by,
                commit_message,
                session_json,
                resolver_session_json,
                held,
                ttl_secs,
                max_per_branch,
            } = *args;
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let anchor = family.anchor;
            let anchor_str = anchor
                .to_str()
                .ok_or_else(|| "repository anchor path is not valid UTF-8".to_string())?;
            match action.as_str() {
                "list" => {
                    let report = waylode_lib::engine::land_proposals::list_proposals_report(
                        &anchor,
                        branch.as_deref(),
                    )
                    .map_err(CommandError::into_message)?;
                    Ok(json!({
                        "ok": true,
                        "action": "list",
                        "branch": branch,
                        "proposals": report.proposals,
                        "skipped": report.skipped,
                    }))
                }
                "read" => {
                    let pkg = if let Some(ref exact_ref) = ref_name {
                        waylode_lib::engine::land_proposals::read_proposal_by_ref(
                            &anchor, exact_ref,
                        )
                        .map_err(CommandError::into_message)?
                    } else {
                        let b = branch.as_deref().ok_or(
                            "proposals read requires --ref or both --branch and --source-oid",
                        )?;
                        let oid = source_oid.as_deref().ok_or(
                            "proposals read requires --ref or both --branch and --source-oid",
                        )?;
                        waylode_lib::engine::land_proposals::read_proposal(&anchor, b, oid)
                            .map_err(CommandError::into_message)?
                    };
                    let proposal_json = pkg.map(|p| {
                        let files: Vec<serde_json::Value> = p
                            .files
                            .iter()
                            .map(|f| {
                                let mut entry = json!({
                                    "path": f.path,
                                    "mode": f.mode,
                                    "blob_oid": f.blob_oid,
                                    "size_bytes": f.bytes.len(),
                                });
                                if include_blobs {
                                    const BLOB_PREVIEW_CAP: usize = 32 * 1024;
                                    let truncated = f.bytes.len() > BLOB_PREVIEW_CAP;
                                    let slice = &f.bytes[..f.bytes.len().min(BLOB_PREVIEW_CAP)];
                                    entry["content"] = json!(String::from_utf8_lossy(slice));
                                    entry["truncated"] = json!(truncated);
                                }
                                entry
                            })
                            .collect();
                        json!({
                            "summary": p.summary,
                            "files": files,
                        })
                    });
                    Ok(json!({
                        "ok": true,
                        "action": "read",
                        "proposal": proposal_json,
                    }))
                }
                "drop" => {
                    let exact_ref = if let Some(ref r) = ref_name {
                        waylode_lib::engine::land_proposals::validate_proposal_ref(r)
                            .map_err(CommandError::into_message)?;
                        r.clone()
                    } else {
                        let b = branch.as_deref().ok_or(
                            "proposals drop requires --ref or both --branch and --source-oid",
                        )?;
                        let oid = source_oid.as_deref().ok_or(
                            "proposals drop requires --ref or both --branch and --source-oid",
                        )?;
                        waylode_lib::engine::land_proposals::proposal_ref_name(b, oid)
                            .map_err(CommandError::into_message)?
                    };
                    let dropped = waylode_lib::engine::land_proposals::drop_proposal_with_gate(
                        &anchor,
                        &exact_ref,
                        &mut |argv| {
                            waylode_lib::harness::guard_argv(anchor_str, argv)
                                .map(drop)
                                .map_err(CommandError::plain)
                        },
                    )
                    .map_err(CommandError::into_message)?;
                    Ok(json!({
                        "ok": true,
                        "action": "drop",
                        "ref_name": exact_ref,
                        "dropped": dropped,
                    }))
                }
                "land" => {
                    let resolved_target = target_branch
                        .as_deref()
                        .or(branch.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or("proposals land requires --target-branch (or --branch)")?
                        .to_string();
                    let exact_ref = if let Some(ref r) = ref_name {
                        waylode_lib::engine::land_proposals::validate_proposal_ref(r)
                            .map_err(CommandError::into_message)?;
                        r.clone()
                    } else {
                        let oid = source_oid
                            .as_deref()
                            .ok_or("proposals land requires --ref or --source-oid")?;
                        waylode_lib::engine::land_proposals::proposal_ref_name(
                            &resolved_target,
                            oid,
                        )
                        .map_err(CommandError::into_message)?
                    };
                    let raw_resolutions = match (resolutions_json, resolutions_file) {
                        (Some(raw), None) => raw,
                        (None, Some(path)) => std::fs::read_to_string(&path).map_err(|e| {
                            format!("failed to read --resolutions-file {path:?}: {e}")
                        })?,
                        (Some(_), Some(_)) => {
                            return Err(
                                "pass only one of --resolutions-json or --resolutions-file"
                                    .to_string(),
                            );
                        }
                        (None, None) => {
                            return Err(
                                "proposals land requires --resolutions-json or --resolutions-file"
                                    .to_string(),
                            );
                        }
                    };
                    let resolutions: Vec<
                        waylode_lib::engine::conflict_service::ProposalResolutionInput,
                    > = serde_json::from_str(&raw_resolutions)
                        .map_err(|e| format!("invalid resolutions JSON: {e}"))?;
                    let session: Option<waylode_lib::engine::git_writer::CommitSessionContext> =
                        match session_json {
                            Some(raw) => Some(
                                serde_json::from_str(&raw)
                                    .map_err(|e| format!("invalid --session-json: {e}"))?,
                            ),
                            None => None,
                        };
                    let resolver_session: Option<
                        waylode_lib::engine::git_writer::CommitSessionContext,
                    > = match resolver_session_json {
                        Some(raw) => Some(
                            serde_json::from_str(&raw)
                                .map_err(|e| format!("invalid --resolver-session-json: {e}"))?,
                        ),
                        None => None,
                    };
                    let outcome =
                        waylode_lib::engine::conflict_service::land_proposal_with_resolutions(
                            waylode_lib::engine::conflict_service::LandProposalServiceRequest {
                                repo_path: anchor_str.to_string(),
                                proposal_ref: exact_ref,
                                target_branch: resolved_target,
                                expected_proposal_commit_oid,
                                expected_target_tip_oid,
                                tree_oid,
                                resolutions,
                                held,
                                resolver,
                                default_resolver: "waylode-worktree".to_string(),
                                requested_by,
                                default_requested_by: "cli".to_string(),
                                commit_message,
                                session,
                                resolver_session,
                            },
                        )?;
                    Ok(json!({
                        "ok": true,
                        "action": "land",
                        "landed": outcome,
                    }))
                }
                "sweep" => {
                    let target_branch = match branch {
                        Some(b) => b,
                        None => compute_default_base(&anchor)
                            .checked()
                            .ok()
                            .and_then(|d| d.base.map(|(n, _)| n))
                            .unwrap_or_else(|| "main".to_string()),
                    };
                    let sweeper = waylode_lib::engine::land_proposals::ProposalSweeper::new(
                        Duration::from_secs(
                            ttl_secs
                                .unwrap_or(waylode_lib::engine::land_proposals::PROPOSAL_TTL_SECS),
                        ),
                        max_per_branch.unwrap_or(
                            waylode_lib::engine::land_proposals::PROPOSAL_MAX_PER_BRANCH,
                        ),
                        waylode_lib::engine::land_proposals::PROPOSAL_SWEEP_TIMEOUT,
                    );
                    let report = sweeper
                        .sweep_branch(&anchor, &target_branch)
                        .map_err(CommandError::into_message)?;
                    Ok(json!({
                        "ok": true,
                        "action": "sweep",
                        "branch": target_branch,
                        "report": report,
                    }))
                }
                other => Err(format!("unknown proposals action {other:?}")),
            }
        }
        Subcommand::CheckpointRestore {
            repo,
            worktree,
            checkpoint_ref,
            force,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let wt_str = worktree
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&repo);
            waylode_lib::harness::guard_command(
                &repo,
                &["git", "read-tree", "--reset", "-u", &checkpoint_ref],
            )
            .map_err(|refusal| say_what_instead(refusal, RESTORE_IN_APP))?;
            let restore = waylode_lib::engine::turn_checkpoint::restore_turn_checkpoint(
                Path::new(&repo),
                Path::new(wt_str),
                &checkpoint_ref,
                force,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "restore": restore,
            }))
        }
        Subcommand::RefInventory { repo } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let inventory = waylode_lib::ops::non_standard_ref_inventory(&repo)
                .map_err(CommandError::into_message)?;
            let summary = if inventory.namespaces.is_empty() {
                "No non-standard refs found".to_string()
            } else {
                let parts: Vec<String> = inventory
                    .namespaces
                    .iter()
                    .map(|ns| format!("{}: {}", ns.namespace, ns.count))
                    .collect();
                format!(
                    "{} non-standard ref(s) across {} namespace(s) ({})",
                    inventory.total_refs,
                    inventory.namespaces.len(),
                    parts.join(", ")
                )
            };
            Ok(json!({
                "ok": true,
                "summary": summary,
                "inventory": inventory,
            }))
        }
        Subcommand::Hygiene {
            register_root,
            auto_worktree_caches,
        } => {
            let cleaner = waylode_lib::storage::hygiene::global::service()
                .map_err(CommandError::into_message)?;
            if let Some(enabled) = auto_worktree_caches {
                cleaner
                    .set_auto_worktree_caches(enabled)
                    .map_err(CommandError::into_message)?;
            }
            if let Some(root) = register_root {
                let now = waylode_lib::storage::hygiene::global::current_time();
                cleaner
                    .ensure_managed_root(Path::new(&root), now)
                    .map_err(CommandError::into_message)?;
            }
            let state = cleaner.state().map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "enabled": state.config.enabled,
                "auto_worktree_caches": state.config.auto_worktree_caches,
                "roots": state.config.roots,
                "scopes": state.config.scopes,
                "clone_budget": state.config.clone_budget,
            }))
        }
    }
}

/// Builds the shared build-cache environment map for `waylode-worktree build`
/// using [`waylode_lib::terminal::agent_build_cache_env`].
///
/// Explicit environment overrides (`RUSTC_WRAPPER`, `WAYLODE_BUILD_CACHE_DIR`,
/// `WAYLODE_WORKTREE_ROOT`, `CARGO_INCREMENTAL`, `PNPM_STORE_DIR`,
/// `UV_CACHE_DIR`) are preserved unless the caller explicitly passed
/// `--rustc-wrapper` on the command line.
fn build_command_env(
    env_lookup: impl Fn(&str) -> Option<String>,
    worktree_root: &Path,
    wrapper_path: &Path,
    explicit_wrapper_flag: bool,
    cache_dir: &Path,
    pnpm_store_dir: Option<&Path>,
    uv_cache_dir: Option<&Path>,
) -> Vec<(&'static str, String)> {
    let is_set = |key: &str| {
        env_lookup(key)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
    };
    let mut env_pairs = waylode_lib::terminal::agent_build_cache_env(
        &env_lookup,
        worktree_root,
        Some(wrapper_path),
        Some(cache_dir),
        pnpm_store_dir,
        uv_cache_dir,
    );
    if explicit_wrapper_flag {
        let wrapper_val = wrapper_path.to_string_lossy().into_owned();
        if let Some(entry) = env_pairs.iter_mut().find(|(k, _)| *k == "RUSTC_WRAPPER") {
            entry.1 = wrapper_val;
        } else {
            env_pairs.push(("RUSTC_WRAPPER", wrapper_val));
        }
        if !is_set("CARGO_INCREMENTAL") && !env_pairs.iter().any(|(k, _)| *k == "CARGO_INCREMENTAL")
        {
            env_pairs.push(("CARGO_INCREMENTAL", "0".to_string()));
        }
    }
    if !is_set(ENV_BUILD_CACHE_DIR) && !is_set(LEGACY_ENV_BUILD_CACHE_DIR) {
        env_pairs.push((
            LEGACY_ENV_BUILD_CACHE_DIR,
            cache_dir.to_string_lossy().into_owned(),
        ));
    }
    if !is_set(ENV_WORKTREE_ROOT) && !is_set(LEGACY_ENV_WORKTREE_ROOT) {
        env_pairs.push((
            LEGACY_ENV_WORKTREE_ROOT,
            worktree_root.to_string_lossy().into_owned(),
        ));
    }
    env_pairs
}

/// What `refresh_seeded_worktree` amounted to, for a command's answer.
struct SeededRefreshReport {
    /// `{kind, reason, decision, cooldown_remaining_ms, index_current}`.
    report: Value,
    /// Whether the index is known to match the tree (built or already fresh).
    current: bool,
}

/// Brings a just-seeded worktree's store to its tree, inline (this process
/// exits when its command returns, so a background build would die with it),
/// and keeps the outcome instead of dropping it.
fn refresh_seeded_inline(path: &str) -> SeededRefreshReport {
    let outcome = waylode_lib::devmap::live::refresh_seeded_worktree(
        path,
        waylode_lib::devmap::live::SeededRefresh::Inline,
    );
    let kind = outcome.kind();
    SeededRefreshReport {
        report: json!({
            "kind": kind.as_str(),
            "index_current": kind.index_is_current(),
            "decision": outcome.decision,
            "reason": outcome.reason,
            "cooldown_remaining_ms": outcome.cooldown_remaining_ms,
        }),
        current: kind.index_is_current(),
    }
}

/// A refresh that left the index possibly stale makes the answer `ok: false`
/// (exit 3, see `main`), while the created worktree's fields stay in it: the
/// worktree exists, so a caller can still find it and retry the refresh.
fn with_refresh_verdict(mut answer: Value) -> Value {
    let stale = answer["devmap_refresh"]["index_current"] == json!(false);
    if stale {
        let kind = answer["devmap_refresh"]["kind"]
            .as_str()
            .unwrap_or("failed")
            .to_owned();
        let reason = answer["devmap_refresh"]["reason"]
            .as_str()
            .map(|r| format!(": {r}"))
            .unwrap_or_default();
        answer["ok"] = json!(false);
        answer["error"] = json!(format!(
            "devmap refresh {kind}{reason}; the worktree exists but its index may be stale"
        ));
    }
    answer
}

fn emit_value(json_mode: bool, value: &Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let encoded = if json_mode {
        serde_json::to_string(value).unwrap_or_else(|_| "{\"ok\":false}".to_string())
    } else {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{\"ok\":false}".to_string())
    };
    out.write_all(encoded.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}

fn emit_error(json_mode: bool, error: &str) {
    if json_mode {
        let payload = json!({
            "ok": false,
            "error": error,
        });
        let _ = emit_value(true, &payload);
    } else {
        let mut err = io::stderr().lock();
        let _ = writeln!(err, "waylode-worktree: {error}");
        let _ = err.flush();
    }
}

/// Exit status of a create that made the worktree but left its DevMap index not
/// current, or a radar run with `--fail-on-incomplete` whose scan was truncated,
/// had scan errors, or left an existing code map unread; the same number waylode-mcp gives an incomplete answer.
const EXIT_INCOMPLETE: i32 = 3;

/// Exit status when `radar --fail-on ...` or `claim --fail-on-conflict` detects
/// an active collision in the requested layer(s).
const EXIT_COLLISION: i32 = 10;

fn normalize_branch_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed)
}

fn filter_radar_for_branch(
    radar: &mut waylode_lib::engine::agent_bus::ParallelAgentRadarReport,
    branch_filter: &str,
    repo_root: Option<&Path>,
) {
    let target = normalize_branch_name(branch_filter);
    let canonical_repo = repo_root.and_then(|p| std::fs::canonicalize(p).ok());
    let is_detached_local = |worktree_path: &str, branch: Option<&str>| -> bool {
        if branch.is_some() {
            return false;
        }
        let Some(ref canon_repo) = canonical_repo else {
            return false;
        };
        std::fs::canonicalize(worktree_path)
            .ok()
            .is_some_and(|p| p == *canon_repo)
    };
    radar.claim_conflicts.retain(|c| {
        normalize_branch_name(&c.branch_a) == target || normalize_branch_name(&c.branch_b) == target
    });
    radar.semantic_conflicts.retain(|c| {
        c.branch_a
            .as_deref()
            .is_some_and(|b| normalize_branch_name(b) == target)
            || c.branch_b
                .as_deref()
                .is_some_and(|b| normalize_branch_name(b) == target)
            || is_detached_local(&c.worktree_a, c.branch_a.as_deref())
            || is_detached_local(&c.worktree_b, c.branch_b.as_deref())
    });
    radar.odb_merge_conflicts.retain(|c| {
        c.branch_a
            .as_deref()
            .is_some_and(|b| normalize_branch_name(b) == target)
            || c.branch_b
                .as_deref()
                .is_some_and(|b| normalize_branch_name(b) == target)
            || is_detached_local(&c.worktree_a, c.branch_a.as_deref())
            || is_detached_local(&c.worktree_b, c.branch_b.as_deref())
    });
}

fn build_cli_radar_check_options(
    check_name: Option<&str>,
    details_url: Option<&str>,
    fail_on_incomplete: bool,
) -> RadarCheckOptions {
    RadarCheckOptions {
        name: check_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_RADAR_CHECK_NAME)
            .to_string(),
        fail_on_incomplete,
        details_url: details_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

fn resolve_head_sha_for_publish(repo: &str, head_sha: Option<&str>) -> Result<String, String> {
    if let Some(explicit) = head_sha.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(explicit.to_string());
    }
    waylode_lib::engine::git_cli::git_text(Path::new(repo), &["rev-parse", "HEAD"])
        .map(|s| s.trim().to_string())
        .map_err(CommandError::into_message)
}

fn load_radar_report_from_file(
    path: &Path,
) -> Result<waylode_lib::engine::agent_bus::ParallelAgentRadarReport, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read radar report {}: {e}", path.display()))?;
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("could not parse radar report JSON {}: {e}", path.display()))?;
    let top_level_verdict: Option<RadarGateVerdict> = parsed
        .get("gate_verdict")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|e| {
            format!(
                "radar report {} has an invalid gate_verdict: {e}",
                path.display()
            )
        })?;
    let report_val = match parsed.get("radar") {
        Some(inner) => inner.clone(),
        None => parsed,
    };
    let mut report: waylode_lib::engine::agent_bus::ParallelAgentRadarReport =
        serde_json::from_value(report_val).map_err(|e| {
            format!(
                "radar report {} does not contain a valid ParallelAgentRadarReport: {e}",
                path.display()
            )
        })?;
    if report.gate_verdict.is_none() {
        report.gate_verdict = top_level_verdict;
    }
    Ok(report)
}

fn format_radar_publish_dry_run(
    remote: &waylode_lib::github::GitHubRepoRef,
    head_sha: &str,
    radar: &waylode_lib::engine::agent_bus::ParallelAgentRadarReport,
    publish_target: RadarPublishTarget,
    options: &RadarCheckOptions,
) -> Result<Value, String> {
    match publish_target {
        RadarPublishTarget::Auto => {
            let check_run = build_radar_check_request(
                remote,
                head_sha,
                radar,
                RadarCheckTarget::CheckRun,
                options,
            )
            .map_err(CommandError::into_message)?;
            let commit_status = build_radar_check_request(
                remote,
                head_sha,
                radar,
                RadarCheckTarget::CommitStatus,
                options,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "dry_run": true,
                "target": "auto",
                "check_run": {
                    "target": RadarCheckTarget::CheckRun,
                    "endpoint": check_run.endpoint,
                    "argv": check_run.argv,
                    "payload": check_run.payload,
                },
                "commit_status": {
                    "target": RadarCheckTarget::CommitStatus,
                    "endpoint": commit_status.endpoint,
                    "argv": commit_status.argv,
                    "payload": commit_status.payload,
                },
            }))
        }
        RadarPublishTarget::CheckRun => {
            let req = build_radar_check_request(
                remote,
                head_sha,
                radar,
                RadarCheckTarget::CheckRun,
                options,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "dry_run": true,
                "target": RadarCheckTarget::CheckRun,
                "endpoint": req.endpoint,
                "argv": req.argv,
                "payload": req.payload,
            }))
        }
        RadarPublishTarget::CommitStatus => {
            let req = build_radar_check_request(
                remote,
                head_sha,
                radar,
                RadarCheckTarget::CommitStatus,
                options,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "dry_run": true,
                "target": RadarCheckTarget::CommitStatus,
                "endpoint": req.endpoint,
                "argv": req.argv,
                "payload": req.payload,
            }))
        }
    }
}

fn publish_radar_report_for_remote_cli(
    remote: &waylode_lib::github::GitHubRepoRef,
    head_sha: &str,
    radar: &waylode_lib::engine::agent_bus::ParallelAgentRadarReport,
    publish_target: RadarPublishTarget,
    options: &RadarCheckOptions,
) -> Result<Value, String> {
    match publish_target {
        RadarPublishTarget::Auto => {
            let outcome =
                publish_radar_pr_check_for_remote_with_fallback(remote, head_sha, radar, options)
                    .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "target": outcome.target,
                "endpoint": outcome.endpoint,
                "fallback_from_error": outcome.fallback_from_error,
                "response": outcome.response,
            }))
        }
        RadarPublishTarget::CheckRun => {
            let response = publish_radar_pr_check_for_remote(
                remote,
                head_sha,
                radar,
                RadarCheckTarget::CheckRun,
                options,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "target": RadarCheckTarget::CheckRun,
                "response": response,
            }))
        }
        RadarPublishTarget::CommitStatus => {
            let response = publish_radar_pr_check_for_remote(
                remote,
                head_sha,
                radar,
                RadarCheckTarget::CommitStatus,
                options,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "target": RadarCheckTarget::CommitStatus,
                "response": response,
            }))
        }
    }
}

fn publish_radar_report_for_cli(
    repo: &str,
    radar: &waylode_lib::engine::agent_bus::ParallelAgentRadarReport,
    publish_target: RadarPublishTarget,
    head_sha: Option<&str>,
    check_name: Option<&str>,
    details_url: Option<&str>,
    fail_on_incomplete: bool,
) -> Value {
    let sha = match resolve_head_sha_for_publish(repo, head_sha) {
        Ok(sha) => sha,
        Err(err) => {
            eprintln!("warning: could not resolve head SHA for radar PR check publish: {err}");
            return json!({
                "ok": false,
                "error": err,
            });
        }
    };
    let options = build_cli_radar_check_options(check_name, details_url, fail_on_incomplete);
    match publish_target {
        RadarPublishTarget::Auto => {
            match publish_radar_pr_check_with_fallback(repo, &sha, radar, &options) {
                Ok(outcome) => json!({
                    "ok": true,
                    "target": outcome.target,
                    "endpoint": outcome.endpoint,
                    "fallback_from_error": outcome.fallback_from_error,
                    "response": outcome.response,
                }),
                Err(err) => {
                    let msg = err.into_message();
                    eprintln!("warning: radar PR check publish failed (non-fatal): {msg}");
                    json!({
                        "ok": false,
                        "error": msg,
                    })
                }
            }
        }
        RadarPublishTarget::CheckRun => {
            match publish_radar_pr_check(repo, &sha, radar, RadarCheckTarget::CheckRun, &options) {
                Ok(response) => json!({
                    "ok": true,
                    "target": RadarCheckTarget::CheckRun,
                    "response": response,
                }),
                Err(err) => {
                    let msg = err.into_message();
                    eprintln!("warning: radar check-run publish failed (non-fatal): {msg}");
                    json!({
                        "ok": false,
                        "error": msg,
                    })
                }
            }
        }
        RadarPublishTarget::CommitStatus => {
            match publish_radar_pr_check(
                repo,
                &sha,
                radar,
                RadarCheckTarget::CommitStatus,
                &options,
            ) {
                Ok(response) => json!({
                    "ok": true,
                    "target": RadarCheckTarget::CommitStatus,
                    "response": response,
                }),
                Err(err) => {
                    let msg = err.into_message();
                    eprintln!("warning: radar commit-status publish failed (non-fatal): {msg}");
                    json!({
                        "ok": false,
                        "error": msg,
                    })
                }
            }
        }
    }
}

fn format_claim_conflicts_error(
    conflicts: &[waylode_lib::engine::agent_bus::ClaimConflict],
) -> String {
    let mut parts = Vec::new();
    for conflict in conflicts.iter().take(5) {
        let mut items = Vec::new();
        if !conflict.overlapping_files.is_empty() {
            items.push(format!("files: {}", conflict.overlapping_files.join(", ")));
        }
        if !conflict.overlapping_symbols.is_empty() {
            items.push(format!(
                "symbols: {}",
                conflict.overlapping_symbols.join(", ")
            ));
        }
        parts.push(format!(
            "{} ({}) <-> {} ({}) [{}]",
            conflict.agent_a,
            conflict.branch_a,
            conflict.agent_b,
            conflict.branch_b,
            items.join("; ")
        ));
    }
    if conflicts.len() > 5 {
        parts.push(format!("... and {} more", conflicts.len() - 5));
    }
    format!(
        "claim collision detected ({} conflict{}): {}",
        conflicts.len(),
        if conflicts.len() == 1 { "" } else { "s" },
        parts.join(" | ")
    )
}

fn compute_radar_gate_verdict(
    radar: &waylode_lib::engine::agent_bus::ParallelAgentRadarReport,
    fail_on: &[RadarFailLayer],
    fail_on_incomplete: bool,
) -> Option<RadarGateVerdict> {
    if fail_on.is_empty() {
        return None;
    }
    let claim_count = radar.claim_conflicts.len();
    let semantic_count = radar.semantic_conflicts.len();
    let odb_confirmed = radar
        .odb_merge_conflicts
        .iter()
        .filter(|c| c.state == "conflict")
        .count();
    let odb_unknown = radar
        .odb_merge_conflicts
        .len()
        .saturating_sub(odb_confirmed);

    let fail_claim = fail_on.contains(&RadarFailLayer::Claim);
    let fail_semantic = fail_on.contains(&RadarFailLayer::Semantic);
    let fail_odb = fail_on.contains(&RadarFailLayer::Odb);

    let mut fail_on_names = Vec::new();
    for layer in fail_on {
        let name = match layer {
            RadarFailLayer::Claim => "claim",
            RadarFailLayer::Semantic => "semantic",
            RadarFailLayer::Odb => "odb",
        };
        if !fail_on_names.iter().any(|existing| existing == name) {
            fail_on_names.push(name.to_string());
        }
    }

    let blocking_by_layer = RadarLayerCounts {
        claim: if fail_claim { claim_count } else { 0 },
        semantic: if fail_semantic { semantic_count } else { 0 },
        odb: if fail_odb { odb_confirmed } else { 0 },
    };
    let advisory_by_layer = RadarLayerCounts {
        claim: if fail_claim { 0 } else { claim_count },
        semantic: if fail_semantic { 0 } else { semantic_count },
        odb: if fail_odb { 0 } else { odb_confirmed },
    };

    let mut failed_layers = Vec::new();
    if blocking_by_layer.claim > 0 {
        failed_layers.push("claim".to_string());
    }
    if blocking_by_layer.semantic > 0 {
        failed_layers.push("semantic".to_string());
    }
    if blocking_by_layer.odb > 0 {
        failed_layers.push("odb".to_string());
    }

    let blocking_conflicts = blocking_by_layer.total();
    let advisory_conflicts = advisory_by_layer.total();
    // An unread code map counts only for whoever asked to hear of it.
    let incomplete = radar.truncated
        || !radar.scan_errors.is_empty()
        || odb_unknown > 0
        || (fail_on_incomplete && radar.semantic_unchecked.is_some());

    let decision = if blocking_conflicts > 0 {
        RadarGateDecision::Fail
    } else if incomplete && fail_on_incomplete {
        RadarGateDecision::Incomplete
    } else {
        RadarGateDecision::Pass
    };

    Some(RadarGateVerdict {
        fail_on: fail_on_names,
        fail_on_incomplete,
        failed_layers,
        blocking_conflicts,
        advisory_conflicts,
        blocking_by_layer,
        advisory_by_layer,
        incomplete,
        decision,
    })
}

fn evaluate_radar_gate(
    radar: &waylode_lib::engine::agent_bus::ParallelAgentRadarReport,
    fail_on: &[RadarFailLayer],
    fail_on_incomplete: bool,
) -> Value {
    let mut report_with_verdict = radar.clone();
    let verdict = compute_radar_gate_verdict(radar, fail_on, fail_on_incomplete);
    if report_with_verdict.gate_verdict.is_none() {
        report_with_verdict.gate_verdict = verdict.clone();
    }
    let gate_verdict = report_with_verdict.gate_verdict.clone();

    let mut failed_layers = Vec::new();
    let mut details = Vec::new();

    if fail_on.contains(&RadarFailLayer::Claim) && !radar.claim_conflicts.is_empty() {
        failed_layers.push("claim");
        details.push(format_claim_conflicts_error(&radar.claim_conflicts));
    }
    if fail_on.contains(&RadarFailLayer::Semantic) && !radar.semantic_conflicts.is_empty() {
        failed_layers.push("semantic");
        let sem_summary: Vec<String> = radar
            .semantic_conflicts
            .iter()
            .take(5)
            .map(|c| {
                format!(
                    "{} <-> {} ({}, {} direct / {} 1-hop)",
                    c.branch_a.as_deref().unwrap_or(&c.worktree_a),
                    c.branch_b.as_deref().unwrap_or(&c.worktree_b),
                    c.relation,
                    c.direct_dirty_node_overlap,
                    c.caller_callee_linked_nodes
                )
            })
            .collect();
        details.push(format!(
            "semantic collision ({}): {}",
            radar.semantic_conflicts.len(),
            sem_summary.join(" | ")
        ));
    }
    if fail_on.contains(&RadarFailLayer::Odb) {
        let odb_confirmed: Vec<_> = radar
            .odb_merge_conflicts
            .iter()
            .filter(|c| c.state == "conflict")
            .collect();
        if !odb_confirmed.is_empty() {
            failed_layers.push("odb");
            let odb_summary: Vec<String> = odb_confirmed
                .iter()
                .take(5)
                .map(|c| {
                    format!(
                        "{} <-> {} [{}]",
                        c.branch_a.as_deref().unwrap_or(&c.worktree_a),
                        c.branch_b.as_deref().unwrap_or(&c.worktree_b),
                        c.paths.join(", ")
                    )
                })
                .collect();
            details.push(format!(
                "ODB merge collision ({}): {}",
                odb_confirmed.len(),
                odb_summary.join(" | ")
            ));
        }
    }

    if !failed_layers.is_empty() {
        let mut out = json!({
            "ok": false,
            "collision": true,
            "failed_layers": failed_layers,
            "error": details.join("; "),
            "radar": report_with_verdict,
        });
        if let Some(v) = gate_verdict {
            out["gate_verdict"] = serde_json::to_value(v).unwrap_or(Value::Null);
        }
        return out;
    }

    let has_unknown_odb = radar
        .odb_merge_conflicts
        .iter()
        .any(|c| c.state != "conflict");
    if fail_on_incomplete
        && (radar.truncated
            || !radar.scan_errors.is_empty()
            || has_unknown_odb
            || radar.semantic_unchecked.is_some())
    {
        let mut reasons = Vec::new();
        if radar.truncated {
            reasons.push("report truncated".to_string());
        }
        if !radar.scan_errors.is_empty() {
            reasons.push(format!("{} scan error(s)", radar.scan_errors.len()));
        }
        if has_unknown_odb {
            reasons.push("unknown ODB merge verdict(s)".to_string());
        }
        if let Some(note) = &radar.semantic_unchecked {
            reasons.push(note.clone());
        }
        let mut out = json!({
            "ok": false,
            "incomplete": true,
            "error": format!("radar scan incomplete: {}", reasons.join(", ")),
            "radar": report_with_verdict,
        });
        if let Some(v) = gate_verdict {
            out["gate_verdict"] = serde_json::to_value(v).unwrap_or(Value::Null);
        }
        return out;
    }

    let mut out = json!({
        "ok": true,
        "radar": report_with_verdict,
    });
    if let Some(v) = gate_verdict {
        out["gate_verdict"] = serde_json::to_value(v).unwrap_or(Value::Null);
    }
    out
}

fn exit_code_for_value(emitted: bool, val: &Value) -> i32 {
    if !emitted {
        return 1;
    }
    let succeeded = val["ok"] != json!(false);
    if succeeded {
        return 0;
    }
    if val["collision"] == json!(true) || val["code"] == json!("preflight_conflict") {
        return EXIT_COLLISION;
    }
    let incomplete = val["incomplete"] == json!(true)
        || val["devmap_refresh"]["index_current"] == json!(false)
        || val["code"].as_str().is_some_and(preflight_has_no_answer);
    if incomplete {
        EXIT_INCOMPLETE
    } else {
        1
    }
}

fn main() {
    waylode_lib::engine::process::run_process_as_background();
    waylode_lib::engine::process::run_process_awaiting_background_budget();
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    waylode_lib::repository_trust::name_the_app_in_refusals();

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (json_mode, cmd) = match parse_cli(&argv) {
        Ok(Invocation::Help) => {
            let mut out = io::stdout().lock();
            let ok = out
                .write_all(USAGE.as_bytes())
                .and_then(|()| out.flush())
                .is_ok();
            std::process::exit(if ok { 0 } else { 1 });
        }
        Ok(Invocation::Version) => {
            let mut out = io::stdout().lock();
            let line = format!("waylode-worktree {VERSION}\n");
            let ok = out
                .write_all(line.as_bytes())
                .and_then(|()| out.flush())
                .is_ok();
            std::process::exit(if ok { 0 } else { 1 });
        }
        Ok(Invocation::Command { json, cmd }) => (json, cmd),
        Err((json_err, msg)) => {
            emit_error(json_err, &msg);
            std::process::exit(2);
        }
    };

    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    log::info!(
        target: "setup",
        "{}",
        waylode_lib::limits::raise_open_file_limit().describe()
    );
    let signals = waylode_lib::procguard::install_signal_handlers();
    if signals.is_armed() {
        log::info!(target: "setup", "{}", signals.describe());
    } else {
        log::warn!(target: "setup", "{}", signals.describe());
    }

    let exit_code = match execute_admitted(cmd) {
        Ok(val) => {
            let emitted = emit_value(json_mode, &val).is_ok();
            // An answer that carries `ok: false` is not a success: name it on
            // stderr. A worktree that was made but whose index is not current
            // is "done but incomplete" (exit 3, as in gitpulse-mcp); any other
            // `ok: false` is a failure (exit 1).
            let succeeded = val["ok"] != json!(false);
            if !succeeded {
                if let Some(error) = val["error"].as_str() {
                    let mut err = io::stderr().lock();
                    let _ = writeln!(err, "waylode-worktree: {error}");
                    let _ = err.flush();
                }
            } else if let Some(message) = val["worktree_stays"].as_str() {
                let mut err = io::stderr().lock();
                let _ = writeln!(err, "waylode-worktree: {message}");
                let _ = err.flush();
            }
            exit_code_for_value(emitted, &val)
        }
        Err(reason) => {
            emit_error(json_mode, &reason);
            1
        }
    };

    if let Some(note) = waylode_lib::engine::process::where_it_is_written() {
        let _ = writeln!(io::stderr().lock(), "{note}");
    }
    let sweep = waylode_lib::procguard::reap_all(waylode_lib::procguard::CHILD_GRACE);
    if sweep.is_complete() {
        log::info!(target: "shutdown", "{}", sweep.describe());
    } else {
        log::warn!(target: "shutdown", "{}", sweep.describe());
    }
    waylode_lib::procguard::exit(exit_code);
}

#[cfg(test)]
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_str(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_cli_handles_help_version_and_sparse_zero_copy_create() {
        assert_eq!(parse_cli(&vec_str(&["--help"])), Ok(Invocation::Help));
        assert_eq!(parse_cli(&vec_str(&["create", "-h"])), Ok(Invocation::Help));
        assert_eq!(parse_cli(&vec_str(&["--version"])), Ok(Invocation::Version));

        let parsed = parse_cli(&vec_str(&[
            "create",
            "--repo",
            "/tmp/repo",
            "--branch",
            "agent/lane-1",
            "--sparse",
            "packages/api, packages/core",
            "--zero-copy",
            "--agent",
            "claude-1",
            "--json",
        ]))
        .expect("valid create args");

        assert_eq!(
            parsed,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Create {
                    repo: "/tmp/repo".to_string(),
                    branch: "agent/lane-1".to_string(),
                    base: None,
                    target: None,
                    sparse: vec!["packages/api".to_string(), "packages/core".to_string()],
                    zero_copy: true,
                    devmap_mode: None,
                    share_cache: true,
                    exec: None,
                    agent: Some("claude-1".to_string()),
                    files: Vec::new(),
                    symbols: Vec::new(),
                    task_id: None,
                    require_preflight: false,
                    force: false,
                    override_reason: None,
                }
            }
        );
    }

    #[test]
    fn parse_cli_accepts_devmap_mode_across_create_switch_and_isolate() {
        let create_stacked = parse_cli(&vec_str(&[
            "create",
            "--repo",
            "/tmp/repo",
            "--branch",
            "agent/stacked",
            "--devmap-mode",
            "stacked",
        ]))
        .expect("create --devmap-mode stacked");
        assert_eq!(
            create_stacked,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Create {
                    repo: "/tmp/repo".to_string(),
                    branch: "agent/stacked".to_string(),
                    base: None,
                    target: None,
                    sparse: Vec::new(),
                    zero_copy: false,
                    devmap_mode: Some(CliDevmapMode::Stacked),
                    share_cache: true,
                    exec: None,
                    agent: None,
                    files: Vec::new(),
                    symbols: Vec::new(),
                    task_id: None,
                    require_preflight: false,
                    force: false,
                    override_reason: None,
                }
            }
        );

        let switch_none = parse_cli(&vec_str(&[
            "switch",
            "--repo",
            "/tmp/repo",
            "--branch",
            "agent/none",
            "--create",
            "--devmap-mode",
            "none",
        ]))
        .expect("switch --devmap-mode none");
        assert_eq!(
            switch_none,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Switch {
                    repo: "/tmp/repo".to_string(),
                    branch: "agent/none".to_string(),
                    create: true,
                    base: None,
                    zero_copy: false,
                    devmap_mode: Some(CliDevmapMode::None),
                    files: Vec::new(),
                    symbols: Vec::new(),
                    task_id: None,
                    require_preflight: false,
                    force: false,
                    override_reason: None,
                }
            }
        );

        let isolate_copy = parse_cli(&vec_str(&[
            "isolate",
            "--repo",
            "/tmp/repo",
            "--worktree",
            "/tmp/wt",
            "--devmap-mode",
            "copy",
        ]))
        .expect("isolate --devmap-mode copy");
        assert_eq!(
            isolate_copy,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Isolate {
                    repo: "/tmp/repo".to_string(),
                    worktree: "/tmp/wt".to_string(),
                    zero_copy: false,
                    devmap_mode: Some(CliDevmapMode::Copy),
                    include_venv: false,
                }
            }
        );

        let bad_mode = parse_cli(&vec_str(&[
            "create",
            "--repo",
            "/tmp/repo",
            "--branch",
            "x",
            "--devmap-mode",
            "bogus",
        ]))
        .expect_err("invalid --devmap-mode must error");
        assert!(bad_mode.1.contains("invalid --devmap-mode"));
    }

    #[test]
    fn parse_cli_rejects_missing_required_flags_empty_lists_and_bad_numbers() {
        let err_empty = parse_cli(&[]).expect_err("empty argv must fail");
        assert!(!err_empty.0);
        assert!(err_empty.1.contains("missing subcommand"));

        let err_missing_branch = parse_cli(&vec_str(&["--json", "create", "--repo", "/tmp/repo"]))
            .expect_err("missing --branch must fail");
        assert!(err_missing_branch.0);
        assert!(err_missing_branch.1.contains("--branch"));

        let err_empty_csv = parse_cli(&vec_str(&[
            "expand-cone",
            "--repo",
            "/tmp/repo",
            "--paths",
            " , , ",
        ]))
        .expect_err("blank csv must fail");
        assert!(err_empty_csv.1.contains("must not be empty"));

        let err_bad_seq = parse_cli(&vec_str(&[
            "msg-inbox",
            "--repo",
            "/tmp/repo",
            "--since-seq",
            "not-a-number",
        ]))
        .expect_err("invalid u64 must fail");
        assert!(err_bad_seq.1.contains("--since-seq"));

        let err_no_candidates = parse_cli(&vec_str(&["plan-wave", "--repo", "/tmp/repo"]))
            .expect_err("a wave plan without candidates must fail");
        assert!(err_no_candidates.1.contains("--candidates-file"));

        let err_unknown = parse_cli(&vec_str(&["radar", "--repo", "/tmp/r", "--bogus"]))
            .expect_err("unknown flag must fail");
        assert!(err_unknown.1.contains("unknown flag"));
    }

    #[test]
    fn parse_cli_handles_build_passthrough_and_cache_stats() {
        let default_build = parse_cli(&vec_str(&["build", "--repo", "/tmp/repo", "--json"]))
            .expect("default build");
        assert_eq!(
            default_build,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Build {
                    repo: "/tmp/repo".to_string(),
                    worktree: None,
                    rustc_wrapper: None,
                    cargo_args: vec!["build".to_string()],
                }
            }
        );

        let custom_build = parse_cli(&vec_str(&[
            "build",
            "--repo",
            "/tmp/repo",
            "--worktree",
            "/tmp/wt-b",
            "--json",
            "--",
            "check",
            "--offline",
            "--message-format=json",
        ]))
        .expect("custom build passthrough");
        assert_eq!(
            custom_build,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Build {
                    repo: "/tmp/repo".to_string(),
                    worktree: Some("/tmp/wt-b".to_string()),
                    rustc_wrapper: None,
                    cargo_args: vec![
                        "check".to_string(),
                        "--offline".to_string(),
                        "--message-format=json".to_string(),
                    ],
                }
            }
        );

        let err_empty_pass = parse_cli(&vec_str(&["build", "--repo", "/tmp/repo", "--"]))
            .expect_err("empty passthrough must fail");
        assert!(err_empty_pass.1.contains("after `--`"));

        let err_non_build_pass = parse_cli(&vec_str(&["status", "--repo", "/tmp/repo", "--", "x"]))
            .expect_err("passthrough on status must fail");
        assert!(err_non_build_pass.1.contains("does not accept passthrough"));

        let stats = parse_cli(&vec_str(&[
            "cache-stats",
            "--repo",
            "/tmp/repo",
            "--prune",
            "--max-bytes",
            "1048576",
            "--json",
        ]))
        .expect("cache-stats");
        assert_eq!(
            stats,
            Invocation::Command {
                json: true,
                cmd: Subcommand::CacheStats {
                    repo: "/tmp/repo".to_string(),
                    prune: true,
                    max_bytes: Some(1_048_576),
                }
            }
        );

        let camp = parse_cli(&vec_str(&[
            "campaign",
            "--repo",
            "/tmp/repo",
            "--action",
            "integrate",
            "--lane",
            "integ",
            "--proposal-id",
            "7",
            "--base-oid",
            "oid-0",
            "--new-oid",
            "oid-1",
            "--verified",
            "--json",
        ]))
        .expect("campaign integrate");
        assert_eq!(
            camp,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Campaign(Box::new(CampaignArgs {
                    repo: "/tmp/repo".to_string(),
                    action: "integrate".to_string(),
                    lane: Some("integ".to_string()),
                    role: None,
                    mode: None,
                    files: Vec::new(),
                    dirs: Vec::new(),
                    kind: None,
                    body: None,
                    base_oid: Some("oid-0".to_string()),
                    new_oid: Some("oid-1".to_string()),
                    proposal_id: Some(7),
                    verified: true,
                }))
            }
        );
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Trusts a fixture for this process only. Nothing takes it back: it ends
    /// with the process, and `revoke` would save an "always ask" record in the
    /// real profile of whoever runs the tests, because this crate links the
    /// library without its test-only store.
    fn trust_for_this_process(repo_str: &str) {
        let view = waylode_lib::repository_trust::inspect(repo_str).expect("inspect trust");
        waylode_lib::repository_trust::grant(repo_str, &view.identity, false)
            .expect("grant session trust");
    }

    fn init_cli_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        run_git(repo, &["init", "-q", "-b", "main"]);
        run_git(repo, &["config", "user.name", "CLI Tester"]);
        run_git(repo, &["config", "user.email", "cli@example.test"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        run_git(repo, &["add", "base.txt"]);
        run_git(repo, &["commit", "-q", "-m", "init"]);
        dir
    }

    #[test]
    fn parse_cli_handles_land_batch_proposals_checkpoint_restore_and_ref_inventory() {
        let batch = parse_cli(&vec_str(&[
            "land-batch",
            "--repo",
            "/tmp/repo",
            "--branches",
            "lane-a,lane-b",
            "--branch",
            "lane-c",
            "--target",
            "main",
            "--squash",
            "--verify-in-scratch",
            "--json",
        ]))
        .expect("land-batch");
        assert_eq!(
            batch,
            Invocation::Command {
                json: true,
                cmd: Subcommand::LandBatch {
                    repo: "/tmp/repo".to_string(),
                    branches: vec![
                        "lane-a".to_string(),
                        "lane-b".to_string(),
                        "lane-c".to_string(),
                    ],
                    target: Some("main".to_string()),
                    squash: true,
                    message: None,
                    verify_in_scratch: true,
                },
            }
        );

        let prop_list = parse_cli(&vec_str(&[
            "proposals",
            "list",
            "--repo",
            "/tmp/repo",
            "--branch",
            "main",
            "--json",
        ]))
        .expect("proposals list");
        assert_eq!(
            prop_list,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Proposals(Box::new(ProposalsArgs {
                    repo: "/tmp/repo".to_string(),
                    action: "list".to_string(),
                    branch: Some("main".to_string()),
                    ..Default::default()
                })),
            }
        );

        let prop_sweep = parse_cli(&vec_str(&[
            "proposals",
            "--action",
            "sweep",
            "--repo",
            "/tmp/repo",
            "--ttl-secs",
            "60",
            "--max-per-branch",
            "2",
        ]))
        .expect("proposals sweep");
        assert_eq!(
            prop_sweep,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Proposals(Box::new(ProposalsArgs {
                    repo: "/tmp/repo".to_string(),
                    action: "sweep".to_string(),
                    ttl_secs: Some(60),
                    max_per_branch: Some(2),
                    ..Default::default()
                })),
            }
        );

        let restore = parse_cli(&vec_str(&[
            "checkpoint-restore",
            "--repo",
            "/tmp/repo",
            "--worktree",
            "/tmp/wt",
            "--ref",
            "refs/gitpulse/turns/0123456789abcdef/0000000000000001",
            "--force",
            "--json",
        ]))
        .expect("checkpoint-restore");
        assert_eq!(
            restore,
            Invocation::Command {
                json: true,
                cmd: Subcommand::CheckpointRestore {
                    repo: "/tmp/repo".to_string(),
                    worktree: Some("/tmp/wt".to_string()),
                    checkpoint_ref: "refs/gitpulse/turns/0123456789abcdef/0000000000000001"
                        .to_string(),
                    force: true,
                },
            }
        );

        let inv = parse_cli(&vec_str(&[
            "ref-inventory",
            "--repo",
            "/tmp/repo",
            "--json",
        ]))
        .expect("ref-inventory");
        assert_eq!(
            inv,
            Invocation::Command {
                json: true,
                cmd: Subcommand::RefInventory {
                    repo: "/tmp/repo".to_string(),
                },
            }
        );
    }

    #[test]
    fn new_subcommands_enforce_trust_and_execute_end_to_end() {
        let dir = init_cli_repo();
        let repo = dir.path();
        let repo_str = repo.to_str().unwrap().to_string();
        let base_oid = run_git(repo, &["rev-parse", "HEAD"]);

        // Untrusted repository is rejected before any engine call runs.
        assert!(execute_subcommand(Subcommand::RefInventory {
            repo: repo_str.clone(),
        })
        .is_err());
        assert!(
            execute_subcommand(Subcommand::Proposals(Box::new(ProposalsArgs {
                repo: repo_str.clone(),
                action: "list".to_string(),
                ..Default::default()
            })))
            .is_err()
        );

        // Grant in-memory session trust (never persisted to disk) and clean up on drop.
        trust_for_this_process(&repo_str);

        // 1. ref-inventory
        run_git(repo, &["update-ref", "refs/backup/manual-1", &base_oid]);
        let inv = execute_subcommand(Subcommand::RefInventory {
            repo: repo_str.clone(),
        })
        .expect("ref-inventory");
        assert_eq!(inv["ok"], json!(true));
        assert_eq!(inv["inventory"]["total_refs"], json!(1));
        assert_eq!(
            inv["inventory"]["namespaces"][0]["namespace"],
            json!("refs/backup")
        );

        // 2. proposals list and sweep
        run_git(repo, &["checkout", "-q", "-b", "feat/prop-1", &base_oid]);
        std::fs::write(repo.join("prop.txt"), "p1\n").unwrap();
        run_git(repo, &["add", "prop.txt"]);
        run_git(repo, &["commit", "-q", "-m", "p1"]);
        let p1_oid = run_git(repo, &["rev-parse", "HEAD"]);

        run_git(repo, &["checkout", "-q", "-b", "feat/prop-2", &base_oid]);
        std::fs::write(repo.join("prop.txt"), "p2\n").unwrap();
        run_git(repo, &["add", "prop.txt"]);
        run_git(repo, &["commit", "-q", "-m", "p2"]);
        let p2_oid = run_git(repo, &["rev-parse", "HEAD"]);

        run_git(repo, &["checkout", "-q", "main"]);
        for oid in [&p1_oid, &p2_oid] {
            waylode_lib::engine::land_proposals::create_proposal(
                repo,
                &waylode_lib::engine::land_proposals::CreateProposalRequest {
                    branch: "main".to_string(),
                    tip_oid: base_oid.clone(),
                    source_commit_oid: oid.clone(),
                    resolver: "cli-test".to_string(),
                    requested_by: "tester".to_string(),
                    files: vec![waylode_lib::engine::land_proposals::ProposedFileInput {
                        path: "prop.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: b"resolved\n".to_vec(),
                    }],
                    expected_old_oid: None,
                },
            )
            .expect("create_proposal");
        }
        let listed = execute_subcommand(Subcommand::Proposals(Box::new(ProposalsArgs {
            repo: repo_str.clone(),
            action: "list".to_string(),
            branch: Some("main".to_string()),
            ..Default::default()
        })))
        .expect("proposals list");
        assert_eq!(listed["ok"], json!(true));
        assert_eq!(listed["proposals"].as_array().unwrap().len(), 2);

        let swept = execute_subcommand(Subcommand::Proposals(Box::new(ProposalsArgs {
            repo: repo_str.clone(),
            action: "sweep".to_string(),
            branch: Some("main".to_string()),
            ttl_secs: Some(3600),
            max_per_branch: Some(1),
            ..Default::default()
        })))
        .expect("proposals sweep");
        assert_eq!(swept["ok"], json!(true));
        assert_eq!(swept["report"]["deleted_excess"], json!(1));
        assert_eq!(swept["report"]["kept"], json!(1));
    }

    #[test]
    fn parse_cli_handles_radar_and_claim_enforcement_flags() {
        let radar = parse_cli(&vec_str(&[
            "--json",
            "radar",
            "--repo",
            "/tmp/repo",
            "--branch",
            "refs/heads/feat/a",
            "--fail-on",
            "odb,claim",
            "--fail-on-incomplete",
        ]))
        .expect("radar parse");
        assert_eq!(
            radar,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Radar {
                    repo: "/tmp/repo".to_string(),
                    branch: Some("refs/heads/feat/a".to_string()),
                    peer_refs: Vec::new(),
                    fail_on: vec![RadarFailLayer::Odb, RadarFailLayer::Claim],
                    fail_on_incomplete: true,
                    publish: false,
                    publish_target: RadarPublishTarget::Auto,
                    head_sha: None,
                    check_name: None,
                    details_url: None,
                },
            }
        );

        let radar_all = parse_cli(&vec_str(&[
            "radar",
            "--repo",
            "/tmp/repo",
            "--fail-on",
            "all",
        ]))
        .expect("radar all parse");
        assert_eq!(
            radar_all,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Radar {
                    repo: "/tmp/repo".to_string(),
                    branch: None,
                    peer_refs: Vec::new(),
                    fail_on: vec![
                        RadarFailLayer::Claim,
                        RadarFailLayer::Semantic,
                        RadarFailLayer::Odb,
                    ],
                    fail_on_incomplete: false,
                    publish: false,
                    publish_target: RadarPublishTarget::Auto,
                    head_sha: None,
                    check_name: None,
                    details_url: None,
                },
            }
        );

        let radar_peer_publish = parse_cli(&vec_str(&[
            "--json",
            "radar",
            "--repo",
            "/tmp/repo",
            "--peer-ref",
            "refs/waylode/pr/10/head",
            "--peer-refs",
            "refs/waylode/pr/11/head,refs/waylode/pr/12/head",
            "--publish",
            "--publish-target",
            "commit-status",
            "--head-sha",
            "0123456789abcdef0123456789abcdef01234567",
            "--check-name",
            "custom/radar",
            "--details-url",
            "https://github.com/acme/repo/actions/runs/1",
        ]))
        .expect("radar peer + publish parse");
        assert_eq!(
            radar_peer_publish,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Radar {
                    repo: "/tmp/repo".to_string(),
                    branch: None,
                    peer_refs: vec![
                        "refs/waylode/pr/10/head".to_string(),
                        "refs/waylode/pr/11/head".to_string(),
                        "refs/waylode/pr/12/head".to_string(),
                    ],
                    fail_on: Vec::new(),
                    fail_on_incomplete: false,
                    publish: true,
                    publish_target: RadarPublishTarget::CommitStatus,
                    head_sha: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
                    check_name: Some("custom/radar".to_string()),
                    details_url: Some("https://github.com/acme/repo/actions/runs/1".to_string()),
                },
            }
        );

        let bad_layer = parse_cli(&vec_str(&[
            "radar",
            "--repo",
            "/tmp/repo",
            "--fail-on",
            "bogus",
        ]));
        assert!(bad_layer.is_err());

        let claim = parse_cli(&vec_str(&[
            "--json",
            "claim",
            "--repo",
            "/tmp/repo",
            "--agent",
            "a1",
            "--branch",
            "feat/a",
            "--files",
            "src/lib.rs",
            "--fail-on-conflict",
        ]))
        .expect("claim parse");
        assert_eq!(
            claim,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Claim {
                    repo: "/tmp/repo".to_string(),
                    agent: "a1".to_string(),
                    branch: "feat/a".to_string(),
                    worktree: None,
                    sparse: Vec::new(),
                    files: vec!["src/lib.rs".to_string()],
                    symbols: Vec::new(),
                    file_symbols: BTreeMap::new(),
                    fail_on_conflict: true,
                },
            }
        );

        let scoped_claim = parse_cli(&vec_str(&[
            "--json",
            "claim",
            "--repo",
            "/tmp/repo",
            "--agent",
            "a1",
            "--branch",
            "feat/a",
            "--files",
            "src/a.rs,src/b.rs",
            "--file-symbols",
            "src/a.rs=alpha,beta",
            "--fail-on-conflict",
        ]))
        .expect("scoped claim parse");
        let mut expected_map = BTreeMap::new();
        expected_map.insert(
            "src/a.rs".to_string(),
            vec!["alpha".to_string(), "beta".to_string()],
        );
        assert_eq!(
            scoped_claim,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Claim {
                    repo: "/tmp/repo".to_string(),
                    agent: "a1".to_string(),
                    branch: "feat/a".to_string(),
                    worktree: None,
                    sparse: Vec::new(),
                    files: vec!["src/a.rs".to_string(), "src/b.rs".to_string()],
                    symbols: Vec::new(),
                    file_symbols: expected_map,
                    fail_on_conflict: true,
                },
            }
        );
    }

    #[test]
    fn an_unread_code_map_is_incomplete_only_under_fail_on_incomplete() {
        let mut report = waylode_lib::engine::agent_bus::ParallelAgentRadarReport {
            worktrees_scanned: 1,
            worktrees_unscanned: 0,
            lanes_registered: 0,
            csr_graph_available: false,
            csr_generation: None,
            claim_conflicts: Vec::new(),
            semantic_conflicts: Vec::new(),
            odb_merge_conflicts: Vec::new(),
            truncated: false,
            scan_errors: Vec::new(),
            // No map at all.
            semantic_unchecked: None,
            gate_verdict: None,
        };
        let layers = [RadarFailLayer::Odb];
        let missing = evaluate_radar_gate(&report, &layers, true);
        assert_eq!(exit_code_for_value(true, &missing), 0);

        report.semantic_unchecked = Some("Symbol-level collisions not checked. why".into());
        let unasked = evaluate_radar_gate(&report, &layers, false);
        assert_eq!(exit_code_for_value(true, &unasked), 0);
        assert_eq!(unasked["gate_verdict"]["incomplete"], json!(false));

        let asked = evaluate_radar_gate(&report, &layers, true);
        assert_eq!(exit_code_for_value(true, &asked), EXIT_INCOMPLETE);
        assert_eq!(asked["gate_verdict"]["incomplete"], json!(true));
        let error = asked["error"].as_str().expect("says why");
        assert!(error.contains("not checked"), "{error}");
    }

    #[test]
    fn radar_gate_exit_codes_handle_clean_collision_and_incomplete() {
        use waylode_lib::engine::agent_bus::{
            ParallelAgentRadarReport, RadarScanError, SemanticLaneConflict,
        };

        let mut report = ParallelAgentRadarReport {
            worktrees_scanned: 2,
            worktrees_unscanned: 0,
            lanes_registered: 1,
            csr_graph_available: true,
            csr_generation: Some(1),
            claim_conflicts: Vec::new(),
            semantic_conflicts: Vec::new(),
            odb_merge_conflicts: Vec::new(),
            truncated: false,
            scan_errors: Vec::new(),
            semantic_unchecked: None,
            gate_verdict: None,
        };

        // Clean report exits 0 even with --fail-on all --fail-on-incomplete.
        let clean = evaluate_radar_gate(
            &report,
            &[
                RadarFailLayer::Claim,
                RadarFailLayer::Semantic,
                RadarFailLayer::Odb,
            ],
            true,
        );
        assert_eq!(clean["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &clean), 0);

        // Truncated / scan_errors fails with EXIT_INCOMPLETE (3) only when --fail-on-incomplete is set.
        report.truncated = true;
        report.scan_errors.push(RadarScanError {
            worktree: "/tmp/wt".to_string(),
            error: "scan budget exhausted".to_string(),
        });
        let inc_advisory = evaluate_radar_gate(&report, &[RadarFailLayer::Odb], false);
        assert_eq!(inc_advisory["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &inc_advisory), 0);

        let inc_enforced = evaluate_radar_gate(&report, &[RadarFailLayer::Odb], true);
        assert_eq!(inc_enforced["ok"], json!(false));
        assert_eq!(exit_code_for_value(true, &inc_enforced), EXIT_INCOMPLETE);

        // Semantic collision triggers EXIT_COLLISION (10) when semantic is in --fail-on.
        report.semantic_conflicts.push(SemanticLaneConflict {
            worktree_a: "/tmp/a".to_string(),
            branch_a: Some("feat/a".to_string()),
            worktree_b: "/tmp/b".to_string(),
            branch_b: Some("feat/b".to_string()),
            relation: "caller_callee_1hop".to_string(),
            direct_dirty_node_overlap: 0,
            caller_callee_linked_nodes: 2,
        });
        let sem_enforced = evaluate_radar_gate(&report, &[RadarFailLayer::Semantic], true);
        assert_eq!(sem_enforced["ok"], json!(false));
        assert_eq!(exit_code_for_value(true, &sem_enforced), EXIT_COLLISION);
    }

    #[test]
    fn radar_gate_verdict_drives_radar_publish_dry_run_and_preserves_legacy_fallback() {
        use waylode_lib::engine::agent_bus::{
            ClaimConflict, ParallelAgentRadarReport, SemanticLaneConflict,
        };

        let report = ParallelAgentRadarReport {
            worktrees_scanned: 2,
            worktrees_unscanned: 0,
            lanes_registered: 2,
            csr_graph_available: true,
            csr_generation: Some(1),
            claim_conflicts: vec![ClaimConflict {
                agent_a: "a1".to_string(),
                branch_a: "feat/a".to_string(),
                agent_b: "a2".to_string(),
                branch_b: "feat/b".to_string(),
                overlapping_files: vec!["src/shared.rs".to_string()],
                overlapping_symbols: Vec::new(),
            }],
            semantic_conflicts: vec![SemanticLaneConflict {
                worktree_a: "/tmp/a".to_string(),
                branch_a: Some("feat/a".to_string()),
                worktree_b: "/tmp/b".to_string(),
                branch_b: Some("feat/b".to_string()),
                relation: "caller_callee_1hop".to_string(),
                direct_dirty_node_overlap: 0,
                caller_callee_linked_nodes: 1,
            }],
            odb_merge_conflicts: Vec::new(),
            truncated: false,
            scan_errors: Vec::new(),
            semantic_unchecked: None,
            gate_verdict: None,
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let sha = "abcdef0123456789abcdef0123456789abcdef01";

        // 1. Report with gate_verdict from `--fail-on odb`: advisory claim + semantic -> success.
        let gate_json = evaluate_radar_gate(&report, &[RadarFailLayer::Odb], false);
        assert_eq!(gate_json["ok"], json!(true));
        assert_eq!(gate_json["gate_verdict"]["decision"], json!("pass"));
        assert_eq!(gate_json["gate_verdict"]["blocking_conflicts"], json!(0));
        assert_eq!(gate_json["gate_verdict"]["advisory_conflicts"], json!(2));

        let report_path = dir.path().join("radar-report.json");
        std::fs::write(
            &report_path,
            serde_json::to_string_pretty(&gate_json).unwrap(),
        )
        .unwrap();
        let dry_run = execute_subcommand(Subcommand::RadarPublish {
            report: report_path.to_string_lossy().into_owned(),
            repo_slug: "bharathvbcr/GitPulse".to_string(),
            head_sha: sha.to_string(),
            publish_target: RadarPublishTarget::Auto,
            check_name: None,
            details_url: None,
            fail_on_incomplete: false,
            dry_run: true,
        })
        .expect("radar-publish dry-run with gate_verdict");
        assert_eq!(
            dry_run["check_run"]["payload"]["conclusion"],
            json!("success")
        );
        assert_eq!(
            dry_run["commit_status"]["payload"]["state"],
            json!("success")
        );

        // 2. Legacy report without gate_verdict: falls back to all-layer failure.
        let legacy_path = dir.path().join("legacy-radar-report.json");
        std::fs::write(
            &legacy_path,
            serde_json::to_string_pretty(&json!({ "ok": true, "radar": report })).unwrap(),
        )
        .unwrap();
        let legacy_dry_run = execute_subcommand(Subcommand::RadarPublish {
            report: legacy_path.to_string_lossy().into_owned(),
            repo_slug: "bharathvbcr/GitPulse".to_string(),
            head_sha: sha.to_string(),
            publish_target: RadarPublishTarget::Auto,
            check_name: None,
            details_url: None,
            fail_on_incomplete: false,
            dry_run: true,
        })
        .expect("radar-publish dry-run with legacy report");
        assert_eq!(
            legacy_dry_run["check_run"]["payload"]["conclusion"],
            json!("failure")
        );
        assert_eq!(
            legacy_dry_run["commit_status"]["payload"]["state"],
            json!("failure")
        );
    }

    #[test]
    fn radar_and_claim_fail_on_collision_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "Waylode Test"]);
        run_git(&repo, &["config", "user.email", "test@waylode.local"]);
        std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
        run_git(&repo, &["add", "shared.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        let wt_a = dir.path().join("wt-a");
        let wt_b = dir.path().join("wt-b");
        let wt_clean = dir.path().join("wt-clean");
        run_git(
            &repo,
            &["worktree", "add", "-b", "feat/a", wt_a.to_str().unwrap()],
        );
        run_git(
            &repo,
            &["worktree", "add", "-b", "feat/b", wt_b.to_str().unwrap()],
        );
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat/clean",
                wt_clean.to_str().unwrap(),
            ],
        );

        std::fs::write(wt_a.join("shared.txt"), "line1\nchange-from-a\nline3\n").unwrap();
        run_git(&wt_a, &["add", "shared.txt"]);
        run_git(&wt_a, &["commit", "-q", "-m", "feat a"]);

        std::fs::write(wt_b.join("shared.txt"), "line1\nchange-from-b\nline3\n").unwrap();
        run_git(&wt_b, &["add", "shared.txt"]);
        run_git(&wt_b, &["commit", "-q", "-m", "feat b"]);

        std::fs::write(wt_clean.join("independent.txt"), "clean\n").unwrap();
        run_git(&wt_clean, &["add", "independent.txt"]);
        run_git(&wt_clean, &["commit", "-q", "-m", "feat clean"]);

        trust_for_this_process(&repo_str);

        // 1. Default radar (no --fail-on) stays backward-compatible: ok: true, exit 0.
        let advisory = execute_subcommand(Subcommand::Radar {
            repo: repo_str.clone(),
            branch: None,
            peer_refs: Vec::new(),
            fail_on: Vec::new(),
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("advisory radar");
        assert_eq!(advisory["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &advisory), 0);
        assert!(
            !advisory["radar"]["odb_merge_conflicts"]
                .as_array()
                .unwrap()
                .is_empty(),
            "expected ODB conflict in radar output: {advisory:#}"
        );

        // 2. radar --fail-on odb returns ok: false and EXIT_COLLISION (10).
        let gated = execute_subcommand(Subcommand::Radar {
            repo: repo_str.clone(),
            branch: None,
            peer_refs: Vec::new(),
            fail_on: vec![RadarFailLayer::Odb],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("gated radar");
        assert_eq!(gated["ok"], json!(false));
        assert_eq!(exit_code_for_value(true, &gated), EXIT_COLLISION);
        assert_eq!(gated["failed_layers"], json!(["odb"]));

        // 3. radar --fail-on odb --branch refs/heads/feat/a fails with exit 10.
        let branch_hit = execute_subcommand(Subcommand::Radar {
            repo: repo_str.clone(),
            branch: Some("refs/heads/feat/a".to_string()),
            peer_refs: Vec::new(),
            fail_on: vec![RadarFailLayer::Odb],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("branch hit radar");
        assert_eq!(branch_hit["ok"], json!(false));
        assert_eq!(exit_code_for_value(true, &branch_hit), EXIT_COLLISION);

        // 4. radar --fail-on odb --branch feat/clean succeeds with exit 0.
        let branch_clean = execute_subcommand(Subcommand::Radar {
            repo: repo_str.clone(),
            branch: Some("feat/clean".to_string()),
            peer_refs: Vec::new(),
            fail_on: vec![RadarFailLayer::Odb],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("branch clean radar");
        assert_eq!(branch_clean["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &branch_clean), 0);

        // 5. Claim conflict: default exits 0; --fail-on-conflict exits 10 and preserves claim_conflicts.
        let first_claim = execute_subcommand(Subcommand::Claim {
            repo: repo_str.clone(),
            agent: "agent-a".to_string(),
            branch: "feat/a".to_string(),
            worktree: Some(wt_a.to_string_lossy().into_owned()),
            sparse: Vec::new(),
            files: vec!["shared.txt".to_string()],
            symbols: Vec::new(),
            file_symbols: BTreeMap::new(),
            fail_on_conflict: true,
        })
        .expect("first claim");
        assert_eq!(first_claim["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &first_claim), 0);

        let second_advisory = execute_subcommand(Subcommand::Claim {
            repo: repo_str.clone(),
            agent: "agent-b".to_string(),
            branch: "feat/b".to_string(),
            worktree: Some(wt_b.to_string_lossy().into_owned()),
            sparse: Vec::new(),
            files: vec!["shared.txt".to_string()],
            symbols: Vec::new(),
            file_symbols: BTreeMap::new(),
            fail_on_conflict: false,
        })
        .expect("second advisory claim");
        assert_eq!(second_advisory["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &second_advisory), 0);
        assert!(!second_advisory["claim_conflicts"]
            .as_array()
            .unwrap()
            .is_empty());

        let second_gated = execute_subcommand(Subcommand::Claim {
            repo: repo_str.clone(),
            agent: "agent-b".to_string(),
            branch: "feat/b".to_string(),
            worktree: Some(wt_b.to_string_lossy().into_owned()),
            sparse: Vec::new(),
            files: vec!["shared.txt".to_string()],
            symbols: Vec::new(),
            file_symbols: BTreeMap::new(),
            fail_on_conflict: true,
        })
        .expect("second gated claim");
        assert_eq!(second_gated["ok"], json!(false));
        assert_eq!(exit_code_for_value(true, &second_gated), EXIT_COLLISION);
        assert!(!second_gated["claim_conflicts"]
            .as_array()
            .unwrap()
            .is_empty());

        // 6. radar --fail-on claim also detects the active lane claim overlap.
        let claim_radar = execute_subcommand(Subcommand::Radar {
            repo: repo_str,
            branch: Some("feat/b".to_string()),
            peer_refs: Vec::new(),
            fail_on: vec![RadarFailLayer::Claim],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("claim radar");
        assert_eq!(claim_radar["ok"], json!(false));
        assert_eq!(exit_code_for_value(true, &claim_radar), EXIT_COLLISION);
        assert_eq!(claim_radar["failed_layers"], json!(["claim"]));
    }

    #[test]
    fn build_command_env_populates_shared_caches_and_preserves_overrides() {
        let wt = PathBuf::from("/tmp/wt-a");
        let wrapper = PathBuf::from("/usr/local/bin/waylode-rustc");
        let cache_dir = PathBuf::from("/tmp/repo/.git/gitpulse/build-cache");
        let pnpm = PathBuf::from("/tmp/shared/pnpm-store");
        let uv = PathBuf::from("/tmp/shared/uv-cache");

        // 1. Unset environment: all 6 shared build-cache vars are populated.
        let unset = build_command_env(
            |_| None,
            &wt,
            &wrapper,
            false,
            &cache_dir,
            Some(&pnpm),
            Some(&uv),
        );
        let map: std::collections::BTreeMap<&str, String> = unset.into_iter().collect();
        assert_eq!(
            map.get("RUSTC_WRAPPER").map(String::as_str),
            Some("/usr/local/bin/waylode-rustc")
        );
        assert_eq!(
            map.get(ENV_BUILD_CACHE_DIR).map(String::as_str),
            Some("/tmp/repo/.git/gitpulse/build-cache")
        );
        assert_eq!(
            map.get(ENV_WORKTREE_ROOT).map(String::as_str),
            Some("/tmp/wt-a")
        );
        assert_eq!(map.get("CARGO_INCREMENTAL").map(String::as_str), Some("0"));
        assert_eq!(
            map.get("PNPM_STORE_DIR").map(String::as_str),
            Some("/tmp/shared/pnpm-store")
        );
        assert_eq!(
            map.get("UV_CACHE_DIR").map(String::as_str),
            Some("/tmp/shared/uv-cache")
        );

        // 2. Explicit user overrides in environment are never overwritten.
        let overridden = build_command_env(
            |key| match key {
                "RUSTC_WRAPPER" => Some("/custom/sccache".to_string()),
                "WAYLODE_BUILD_CACHE_DIR" => Some("/custom/cache".to_string()),
                "WAYLODE_WORKTREE_ROOT" => Some("/custom/root".to_string()),
                "CARGO_INCREMENTAL" => Some("1".to_string()),
                "PNPM_STORE_DIR" => Some("/custom/pnpm".to_string()),
                "UV_CACHE_DIR" => Some("/custom/uv".to_string()),
                _ => None,
            },
            &wt,
            &wrapper,
            false,
            &cache_dir,
            Some(&pnpm),
            Some(&uv),
        );
        assert!(
            overridden.is_empty(),
            "explicit user overrides must not be overwritten: {overridden:?}"
        );

        // 3. Explicit --rustc-wrapper CLI flag overrides RUSTC_WRAPPER while still respecting CARGO_INCREMENTAL.
        let cli_flag = build_command_env(
            |key| match key {
                "RUSTC_WRAPPER" => Some("/env/sccache".to_string()),
                "CARGO_INCREMENTAL" => Some("1".to_string()),
                _ => None,
            },
            &wt,
            &wrapper,
            true,
            &cache_dir,
            Some(&pnpm),
            Some(&uv),
        );
        let cli_map: std::collections::BTreeMap<&str, String> = cli_flag.into_iter().collect();
        assert_eq!(
            cli_map.get("RUSTC_WRAPPER").map(String::as_str),
            Some("/usr/local/bin/waylode-rustc")
        );
        assert!(
            !cli_map.contains_key("CARGO_INCREMENTAL"),
            "explicit CARGO_INCREMENTAL=1 must be preserved"
        );
    }

    #[test]
    fn hygiene_cli_parses_manual_only_and_auto_flags() {
        let manual =
            parse_cli(&vec_str(&["hygiene", "--manual-only"])).expect("parse --manual-only");
        assert_eq!(
            manual,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Hygiene {
                    register_root: None,
                    auto_worktree_caches: Some(false),
                },
            }
        );

        let no_auto = parse_cli(&vec_str(&[
            "hygiene",
            "--no-auto-worktree-caches",
            "--json",
        ]))
        .expect("parse --no-auto-worktree-caches");
        assert_eq!(
            no_auto,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Hygiene {
                    register_root: None,
                    auto_worktree_caches: Some(false),
                },
            }
        );

        let register = parse_cli(&vec_str(&[
            "hygiene",
            "--register-root",
            "/tmp/managed-repo",
            "--auto-worktree-caches",
        ]))
        .expect("parse --register-root");
        assert_eq!(
            register,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Hygiene {
                    register_root: Some("/tmp/managed-repo".to_string()),
                    auto_worktree_caches: Some(true),
                },
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn create_exec_injects_shared_build_cache_env() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(&repo, &["add", "README.md"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        let repo_str = repo.to_string_lossy().into_owned();
        trust_for_this_process(&repo_str);
        let out = execute_subcommand(Subcommand::Create {
            repo: repo_str,
            branch: "feat/exec-env".to_string(),
            base: Some("main".to_string()),
            target: None,
            sparse: Vec::new(),
            zero_copy: false,
            devmap_mode: Some(CliDevmapMode::None),
            share_cache: false,
            exec: Some(
                "printf 'PNPM=%s\\nUV=%s\\n' \"$PNPM_STORE_DIR\" \"$UV_CACHE_DIR\"".to_string(),
            ),
            agent: None,
            files: Vec::new(),
            symbols: Vec::new(),
            task_id: None,
            require_preflight: false,
            force: false,
            override_reason: None,
        })
        .expect("create --exec");
        let cmd_out = out["command_output"].as_str().unwrap_or("");
        assert!(
            cmd_out.contains("PNPM=/") && cmd_out.contains("UV=/"),
            "expected PNPM_STORE_DIR and UV_CACHE_DIR in create --exec env, got: {cmd_out:?}"
        );
    }

    #[test]
    fn radar_succeeds_on_inert_unapproved_single_worktree_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("inert-ci-repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "Waylode Test"]);
        run_git(&repo, &["config", "user.email", "test@waylode.local"]);
        std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
        run_git(&repo, &["add", "shared.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "base"]);
        run_git(&repo, &["checkout", "-q", "--detach", "HEAD"]);

        let clean = execute_subcommand(Subcommand::Radar {
            repo: repo.to_string_lossy().into_owned(),
            branch: Some("feat/current-pr".to_string()),
            peer_refs: Vec::new(),
            fail_on: vec![RadarFailLayer::Odb],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("radar on inert repo should succeed without approval");
        assert_eq!(clean["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &clean), 0);
    }

    #[test]
    fn radar_compares_peer_refs_only_in_an_approved_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("inert-ci-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "Waylode Test"]);
        run_git(&repo, &["config", "user.email", "test@waylode.local"]);
        std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
        run_git(&repo, &["add", "shared.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "base"]);

        // Create peer PR #101 ref that conflicts with our PR branch.
        run_git(&repo, &["checkout", "-q", "-b", "peer/conflict"]);
        std::fs::write(repo.join("shared.txt"), "line1\npeer-101\nline3\n").unwrap();
        run_git(&repo, &["add", "shared.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "peer 101"]);
        run_git(&repo, &["update-ref", "refs/waylode/pr/101/head", "HEAD"]);

        // Create peer PR #102 ref that touches an unrelated file (clean against HEAD).
        run_git(&repo, &["checkout", "-q", "main"]);
        run_git(&repo, &["checkout", "-q", "-b", "peer/clean"]);
        std::fs::write(repo.join("other.txt"), "independent\n").unwrap();
        run_git(&repo, &["add", "other.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "peer 102"]);
        run_git(&repo, &["update-ref", "refs/waylode/pr/102/head", "HEAD"]);

        // Check out our PR branch in detached HEAD (matching GitHub Actions checkout),
        // with ONLY ONE local worktree and NO session trust approval.
        run_git(&repo, &["checkout", "-q", "main"]);
        run_git(&repo, &["checkout", "-q", "-b", "feat/current-pr"]);
        std::fs::write(repo.join("shared.txt"), "line1\ncurrent-pr\nline3\n").unwrap();
        run_git(&repo, &["add", "shared.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "current pr"]);
        run_git(&repo, &["checkout", "-q", "--detach", "HEAD"]);

        // Nobody has approved this repository yet.
        let compare_with_102 = || Subcommand::Radar {
            repo: repo_str.clone(),
            branch: Some("feat/current-pr".to_string()),
            peer_refs: vec!["refs/waylode/pr/102/head".to_string()],
            fail_on: vec![RadarFailLayer::Odb],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        };
        execute_subcommand(compare_with_102()).expect_err("an unapproved repository");
        trust_for_this_process(&repo_str);

        // 1. Against clean peer ref only -> exits 0.
        let clean = execute_subcommand(Subcommand::Radar {
            repo: repo_str.clone(),
            branch: Some("feat/current-pr".to_string()),
            peer_refs: vec!["refs/waylode/pr/102/head".to_string()],
            fail_on: vec![RadarFailLayer::Odb],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("radar against a clean peer ref");
        assert_eq!(clean["ok"], json!(true));
        assert_eq!(exit_code_for_value(true, &clean), 0);

        // 2. Against conflicting peer ref -> exits 10 (EXIT_COLLISION) even on detached HEAD.
        let colliding = execute_subcommand(Subcommand::Radar {
            repo: repo_str,
            branch: Some("feat/current-pr".to_string()),
            peer_refs: vec![
                "refs/waylode/pr/102/head".to_string(),
                "refs/waylode/pr/101/head".to_string(),
            ],
            fail_on: vec![RadarFailLayer::Odb],
            fail_on_incomplete: false,
            publish: false,
            publish_target: RadarPublishTarget::Auto,
            head_sha: None,
            check_name: None,
            details_url: None,
        })
        .expect("radar peer conflict scan on inert repo");
        assert_eq!(colliding["ok"], json!(false));
        assert_eq!(exit_code_for_value(true, &colliding), EXIT_COLLISION);
        assert_eq!(colliding["failed_layers"], json!(["odb"]));
        let odb_list = colliding["radar"]["odb_merge_conflicts"]
            .as_array()
            .unwrap();
        assert_eq!(odb_list.len(), 1);
        assert_eq!(odb_list[0]["branch_b"], json!("refs/waylode/pr/101/head"));
        assert_eq!(odb_list[0]["paths"], json!(["shared.txt"]));
    }

    #[test]
    fn cli_publish_options_drive_check_run_and_commit_status_fallback_payloads() {
        use waylode_lib::engine::agent_bus::{OdbPairConflict, ParallelAgentRadarReport};
        use waylode_lib::github::{
            publish_radar_pr_check_with_transport, GitHubRepoRef, RadarCheckTarget,
        };

        let remote = GitHubRepoRef {
            host: "github.com".to_string(),
            owner: "bharathvbcr".to_string(),
            name: "GitPulse".to_string(),
        };
        let sha = "abcdef0123456789abcdef0123456789abcdef01";
        let report = ParallelAgentRadarReport {
            worktrees_scanned: 1,
            worktrees_unscanned: 0,
            lanes_registered: 0,
            csr_graph_available: false,
            csr_generation: None,
            claim_conflicts: Vec::new(),
            semantic_conflicts: Vec::new(),
            odb_merge_conflicts: vec![OdbPairConflict {
                worktree_a: "/tmp/ci".into(),
                branch_a: None,
                worktree_b: "peer-ref:refs/waylode/pr/42/head".into(),
                branch_b: Some("refs/waylode/pr/42/head".into()),
                state: "conflict".into(),
                paths: vec!["src/main.rs".into()],
                paths_total: 1,
                reason: None,
            }],
            truncated: false,
            scan_errors: Vec::new(),
            semantic_unchecked: None,
            gate_verdict: None,
        };
        let opts = build_cli_radar_check_options(
            Some("waylode/collision-radar"),
            Some("https://github.com/bharathvbcr/GitPulse/actions/runs/123"),
            false,
        );

        let mut requests = Vec::new();
        let outcome = publish_radar_pr_check_with_transport(&remote, sha, &report, &opts, |req| {
            requests.push(req.clone());
            if req.endpoint.ends_with("/check-runs") {
                Err(CommandError::plain(
                    "403 checks:write unavailable on fork PR",
                ))
            } else {
                Ok(json!({ "state": "failure", "context": "waylode/collision-radar" }))
            }
        })
        .expect("CLI publish transport fallback");

        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].endpoint,
            "repos/bharathvbcr/GitPulse/check-runs"
        );
        assert_eq!(requests[0].payload["conclusion"], "failure");
        assert_eq!(
            requests[0].payload["details_url"],
            "https://github.com/bharathvbcr/GitPulse/actions/runs/123"
        );
        assert_eq!(
            requests[1].endpoint,
            format!("repos/bharathvbcr/GitPulse/statuses/{sha}")
        );
        assert_eq!(requests[1].payload["state"], "failure");
        assert_eq!(
            requests[1].payload["target_url"],
            "https://github.com/bharathvbcr/GitPulse/actions/runs/123"
        );
        assert_eq!(outcome.target, RadarCheckTarget::CommitStatus);
    }

    #[test]
    fn parse_cli_handles_radar_publish_flags_and_missing_requirements() {
        let parsed = parse_cli(&vec_str(&[
            "--json",
            "radar-publish",
            "--report",
            "/tmp/radar-report.json",
            "--repo-slug",
            "bharathvbcr/GitPulse",
            "--head-sha",
            "0123456789abcdef0123456789abcdef01234567",
            "--publish-target",
            "commit-status",
            "--check-name",
            "waylode/collision-radar",
            "--details-url",
            "https://github.com/bharathvbcr/GitPulse/actions/runs/42",
            "--fail-on-incomplete",
            "--dry-run",
        ]))
        .expect("parse radar-publish");
        assert_eq!(
            parsed,
            Invocation::Command {
                json: true,
                cmd: Subcommand::RadarPublish {
                    report: "/tmp/radar-report.json".to_string(),
                    repo_slug: "bharathvbcr/GitPulse".to_string(),
                    head_sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
                    publish_target: RadarPublishTarget::CommitStatus,
                    check_name: Some("waylode/collision-radar".to_string()),
                    details_url: Some(
                        "https://github.com/bharathvbcr/GitPulse/actions/runs/42".to_string()
                    ),
                    fail_on_incomplete: true,
                    dry_run: true,
                }
            }
        );

        let missing_slug = parse_cli(&vec_str(&[
            "radar-publish",
            "--report",
            "/tmp/radar-report.json",
            "--head-sha",
            "01234567",
        ]))
        .expect_err("missing --repo-slug must fail");
        assert!(missing_slug.1.contains("--repo-slug"));

        let missing_sha = parse_cli(&vec_str(&[
            "radar-publish",
            "--report",
            "/tmp/radar-report.json",
            "--repo-slug",
            "bharathvbcr/GitPulse",
        ]))
        .expect_err("missing --head-sha must fail");
        assert!(missing_sha.1.contains("--head-sha"));
    }

    #[test]
    fn parse_cli_handles_proposals_read_land_and_drop_with_sessions() {
        let read_cmd = parse_cli(&vec_str(&[
            "--json",
            "proposals",
            "--repo",
            "/tmp/repo",
            "--action",
            "read",
            "--proposal-ref",
            "refs/waylode/proposals/feat/a/1234",
        ]))
        .expect("parse proposals read");
        assert!(matches!(
            read_cmd,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Proposals(ref args),
            } if args.action == "read"
                && args.ref_name.as_deref() == Some("refs/waylode/proposals/feat/a/1234")
        ));

        let land_cmd = parse_cli(&vec_str(&[
            "--json",
            "proposals",
            "--repo",
            "/tmp/repo",
            "--action",
            "land",
            "--proposal-ref",
            "refs/waylode/proposals/feat/a/1234",
            "--target",
            "main",
            "--resolutions-json",
            "[{\"path\":\"src/lib.rs\",\"choice\":\"content\",\"content\":\"ok\\n\"}]",
            "--session-json",
            "{\"agent\":\"claude-code\"}",
            "--resolver-session-json",
            "{\"agent\":\"codex\"}",
        ]))
        .expect("parse proposals land");
        assert!(matches!(
            land_cmd,
            Invocation::Command {
                json: true,
                cmd: Subcommand::Proposals(ref args),
            } if args.action == "land"
                && args.target_branch.as_deref() == Some("main")
                && args.resolutions_json.is_some()
                && args.session_json.is_some()
                && args.resolver_session_json.is_some()
        ));

        let drop_cmd = parse_cli(&vec_str(&[
            "proposals",
            "--repo",
            "/tmp/repo",
            "--action",
            "drop",
            "--proposal-ref",
            "refs/waylode/proposals/feat/a/1234",
        ]))
        .expect("parse proposals drop");
        assert!(matches!(
            drop_cmd,
            Invocation::Command {
                json: false,
                cmd: Subcommand::Proposals(ref args),
            } if args.action == "drop"
        ));
    }

    #[test]
    fn proposals_read_land_with_content_chunks_sessions_and_drop_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        run_git(repo, &["init", "-q", "-b", "main"]);
        run_git(repo, &["config", "user.name", "Waylode Test"]);
        run_git(repo, &["config", "user.email", "test@waylode.local"]);

        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        std::fs::write(repo.join("a.txt"), "base-a\n").unwrap();
        std::fs::write(repo.join("b.txt"), "base-b\n").unwrap();
        run_git(repo, &["add", ".waylode/ci.toml", "a.txt", "b.txt"]);
        run_git(repo, &["commit", "-q", "-m", "base"]);

        run_git(repo, &["checkout", "-q", "-b", "feat/prop"]);
        std::fs::write(repo.join("a.txt"), "theirs-a\n").unwrap();
        std::fs::write(repo.join("b.txt"), "theirs-b\n").unwrap();
        run_git(repo, &["add", "a.txt", "b.txt"]);
        run_git(repo, &["commit", "-q", "-m", "feat"]);
        let feat_oid = run_git(repo, &["rev-parse", "HEAD"]);

        run_git(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("a.txt"), "ours-a\n").unwrap();
        std::fs::write(repo.join("b.txt"), "ours-b\n").unwrap();
        run_git(repo, &["add", "a.txt", "b.txt"]);
        run_git(repo, &["commit", "-q", "-m", "main"]);
        let main_oid = run_git(repo, &["rev-parse", "HEAD"]);

        let repo_str = repo.to_string_lossy().to_string();
        trust_for_this_process(&repo_str);

        let summary = waylode_lib::engine::land_proposals::create_proposal(
            repo,
            &waylode_lib::engine::land_proposals::CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "cli-test".to_string(),
                requested_by: "tester".to_string(),
                files: vec![
                    waylode_lib::engine::land_proposals::ProposedFileInput {
                        path: "a.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: b"proposed-a\n".to_vec(),
                    },
                    waylode_lib::engine::land_proposals::ProposedFileInput {
                        path: "b.txt".to_string(),
                        mode: "100644".to_string(),
                        bytes: b"proposed-b\n".to_vec(),
                    },
                ],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");

        // 1. proposals read --include-blobs
        let read_out = execute_subcommand(Subcommand::Proposals(Box::new(ProposalsArgs {
            repo: repo_str.clone(),
            action: "read".to_string(),
            ref_name: Some(summary.ref_name.clone()),
            include_blobs: true,
            ..Default::default()
        })))
        .expect("proposals read");
        assert_eq!(read_out["ok"], json!(true));
        assert_eq!(read_out["action"], json!("read"));
        let files = read_out["proposal"]["files"].as_array().expect("files");
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["content"], json!("proposed-a\n"));

        // 2. proposals land with content + chunks + session + resolver_session
        let resolutions = json!([
            {
                "file_path": "a.txt",
                "choice": "content",
                "content": "merged-a-via-cli\n"
            },
            {
                "file_path": "b.txt",
                "choice": "chunks",
                "chunks": [
                    { "choice": "both_ours_first" }
                ]
            }
        ]);
        run_git(repo, &["config", "waylode.provenanceTrailers", "true"]);
        let session = json!({
            "session_id": "sess-origin-cli",
            "actor_kind": "claude-code",
            "summary": "originating task"
        });
        let resolver_session = json!({
            "session_id": "sess-resolver-cli",
            "actor_kind": "codex"
        });
        let land_out = execute_subcommand(Subcommand::Proposals(Box::new(ProposalsArgs {
            repo: repo_str.clone(),
            action: "land".to_string(),
            ref_name: Some(summary.ref_name.clone()),
            target_branch: Some("main".to_string()),
            resolutions_json: Some(resolutions.to_string()),
            session_json: Some(session.to_string()),
            resolver_session_json: Some(resolver_session.to_string()),
            ..Default::default()
        })))
        .expect("proposals land");
        assert_eq!(land_out["ok"], json!(true));
        let landed_oid = land_out["landed"]["landed_oid"]
            .as_str()
            .expect("landed_oid");
        assert_eq!(
            run_git(repo, &["show", &format!("{landed_oid}:a.txt")]),
            "merged-a-via-cli"
        );
        let b_content = run_git(repo, &["show", &format!("{landed_oid}:b.txt")]);
        assert!(b_content.contains("ours-b") && b_content.contains("theirs-b"));
        let commit_msg = run_git(repo, &["log", "-1", "--format=%B", landed_oid]);
        assert!(
            commit_msg.contains("Waylode-Session: sess-origin-cli"),
            "{commit_msg}"
        );
        assert!(
            commit_msg.contains("Waylode-Actor: claude-code"),
            "{commit_msg}"
        );
        let note = waylode_lib::engine::provenance::read_session_note(&repo_str, landed_oid)
            .expect("read_session_note")
            .expect("session note recorded on landed commit");
        assert_eq!(note.session_id, "sess-origin-cli");
        assert!(
            note.summary
                .as_deref()
                .unwrap_or("")
                .contains("sess-resolver-cli"),
            "expected resolver session in note summary: {:?}",
            note.summary
        );

        // 3. Create another proposal and drop it via `proposals drop`
        let new_tip = run_git(repo, &["rev-parse", "refs/heads/main"]);
        let drop_summary = waylode_lib::engine::land_proposals::create_proposal(
            repo,
            &waylode_lib::engine::land_proposals::CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: new_tip,
                source_commit_oid: feat_oid,
                resolver: "cli-test".to_string(),
                requested_by: "tester".to_string(),
                files: vec![waylode_lib::engine::land_proposals::ProposedFileInput {
                    path: "a.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"drop-me\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal for drop");

        let drop_out = execute_subcommand(Subcommand::Proposals(Box::new(ProposalsArgs {
            repo: repo_str.clone(),
            action: "drop".to_string(),
            ref_name: Some(drop_summary.ref_name.clone()),
            ..Default::default()
        })))
        .expect("proposals drop");
        assert_eq!(drop_out["ok"], json!(true));
        assert_eq!(drop_out["dropped"], json!(true));
    }
}
