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
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use waylode_lib::codeintel::{
    load_worktree_overlay, provision_worktree_devmap, provision_worktree_devmap_zero_copy,
    sync_worktree_overlay,
};
use waylode_lib::engine::agent_bus::{
    list_lanes, post_message, read_messages, register_or_update_lane,
    register_or_update_lane_with_conflicts, release_lane, scan_parallel_agent_radar, MessageOrigin,
};
use waylode_lib::engine::cow_clone::{clone_ignored_caches, CacheSelection};
use waylode_lib::engine::git_reader::compute_default_base;
use waylode_lib::engine::process::capture_command;
use waylode_lib::engine::worktree::{
    add_sparse_worktree_zero_copy, add_worktree, add_worktree_argv, add_worktree_with_devmap,
    expand_sparse_cone_with_devmap, list_worktrees, merge_worktree_pipeline, prune_worktree,
    reap_processes_in_dir, remove_worktree, remove_worktree_argv, resolve_worktree_family,
    resolve_worktree_path_for_branch, user_changed_paths, verify_branch_integration, DevmapMode,
    DevmapOutcome,
};
use waylode_lib::ipc_error::CommandError;
use waylode_worktree::build_cache::{
    inspect_or_prune_cache, resolve_build_cache_dir, resolve_repo_build_cache_dir,
    resolve_waylode_rustc_bin, ENV_BUILD_CACHE_DIR, ENV_WORKTREE_ROOT, LEGACY_ENV_BUILD_CACHE_DIR,
    LEGACY_ENV_WORKTREE_ROOT,
};
use waylode_worktree::campaign_formal::{
    audit_repo_campaign, CampaignController, LaneRole, LeaseMode, LeaseScope,
};
use waylode_worktree::pr::{execute_pr, PrAction, PrMergeMethod};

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
      --base <rev>       Starting revision / branch
      --target <dir>     Explicit absolute target directory
      --sparse <p1,p2>   Comma-separated paths for DevMap-guided sparse --cone checkout
      --zero-copy        Share anchor DevMap SQLite/CSR/CAS via stack_lease.json + base_store_ref.json
      --devmap-mode <m>  DevMap provisioning mode: copy, stacked, zero-copy, or none
      --no-cache         Skip Copy-on-Write ignored build cache cloning
      --exec <cmd>       Guard and run a post-create command (60s timeout)
      --agent <id>       Register the lane in <git-common-dir>/gitpulse/lanes/claims.json

      A copied DevMap store is refreshed inline before create returns. The answer
      carries devmap_refresh {kind: built|fresh|deferred|cooled_down|busy|failed,
      reason}; devmap_seeded is true only for built or fresh. Any other kind
      (index possibly stale) makes the answer ok:false, names it on stderr and
      exits 3 (done but incomplete, the status waylode-mcp uses for an
      incomplete answer); the worktree still exists and its path is in the
      answer. Exit codes: 0 success, 1 failure, 2 usage error, 3 created but
      the index is not current. Exit 1 means nothing was created, except when
      the --exec guard or command fails: that runs after the worktree exists,
      so read the state back (`status`) before retrying the create.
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
      --force            Prune even if unintegrated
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

    pr                   Pull request sync, patch-ID clustering, dry-run planning & approval-gated apply
      sync               Fetch refs/pull/<n>/head locally (or inspect offline with --offline)
        --repo <path>    Repository checkout path (required)
        --remote <name>  Git remote name (default: origin)
        --pr <n1,n2>     Comma-separated PR numbers to fetch
        --offline        Inspect locally fetched PR refs without contacting remote
      cluster            Cluster locally fetched PRs by canonical git patch-id --stable
        --repo <path>    Repository checkout path (required)
        --base <ref>     Base ref to diff against
        --locked-branch <b1,b2> Locked-in branch names
      dry-run            Build deterministic, SHA-256 hash-pinned merge and duplicate-closure plan
        --repo <path>    Repository checkout path (required)
        --base <ref>     Base ref
        --method <m>     Merge strategy: squash (default), merge, or rebase
        --delete-branch  Request branch deletion for non-locked merged PRs
        --locked-branch <b1,b2> Locked-in branch names
      apply              Execute an approval-gated PR merge/closure plan (fails closed without plan_hash + approval_receipt)
        --repo <path>    Repository checkout path (required)
        --plan-hash <h>  Verified SHA-256 plan_hash from pr dry-run (required)
        --approval-receipt <r> Explicit approval receipt (required)
        --approved-by <id> Optional approver identifier
        --base <ref>     Base ref matching the plan
        --method <m>     Merge strategy matching the plan
        --delete-branch  Request branch deletion for non-locked merged PRs
        --locked-branch <b1,b2> Locked-in branch names
        --expect-head-sha <pr=sha> Repeatable pinned head SHA assertion
        --rate-limit-delay-ms <ms> Delay in ms between remote mutations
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
    },
    Switch {
        repo: String,
        branch: String,
        create: bool,
        base: Option<String>,
        zero_copy: bool,
        devmap_mode: Option<CliDevmapMode>,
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
    Proposals {
        repo: String,
        action: String,
        branch: Option<String>,
        ttl_secs: Option<u64>,
        max_per_branch: Option<usize>,
    },
    CheckpointRestore {
        repo: String,
        worktree: Option<String>,
        checkpoint_ref: String,
        force: bool,
    },
    RefInventory {
        repo: String,
    },
    Pr {
        repo: String,
        action: PrAction,
    },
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
            }
        }
        "switch" => {
            let mut repo = None;
            let mut branch = None;
            let mut create = false;
            let mut base = None;
            let mut zero_copy = false;
            let mut devmap_mode = None;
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
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    other => return Err((json_mode, format!("unknown flag for radar: {other}"))),
                }
                i += 1;
            }
            Subcommand::Radar {
                repo: require_flag(repo, "--repo", "radar").map_err(map_err)?,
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
            let mut ttl_secs = None;
            let mut max_per_branch = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "list" | "sweep" if action.is_none() => {
                        action = Some(rest[i].clone());
                    }
                    "--action" => {
                        action = Some(take_val(rest, &mut i, "--action").map_err(map_err)?)
                    }
                    "--repo" => repo = Some(take_val(rest, &mut i, "--repo").map_err(map_err)?),
                    "--branch" => {
                        branch = Some(take_val(rest, &mut i, "--branch").map_err(map_err)?)
                    }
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
                    "proposals requires `list` or `sweep` (positional or via --action)".to_string(),
                )
            })?;
            let normalized = act.trim().to_ascii_lowercase();
            if normalized != "list" && normalized != "sweep" {
                return Err((
                    json_mode,
                    format!("unknown proposals action {act:?} (expected list or sweep)"),
                ));
            }
            Subcommand::Proposals {
                repo: require_flag(repo, "--repo", "proposals").map_err(map_err)?,
                action: normalized,
                branch,
                ttl_secs,
                max_per_branch,
            }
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
        "pr" => {
            if rest.is_empty() {
                return Err((
                    json_mode,
                    "pr requires an action: sync, cluster, dry-run, or apply".to_string(),
                ));
            }
            let pr_action_name = rest[0].as_str();
            let pr_rest = &rest[1..];
            match pr_action_name {
                "sync" => {
                    let mut repo = None;
                    let mut remote = "origin".to_string();
                    let mut pr_numbers = Vec::new();
                    let mut offline = false;
                    let mut i = 0;
                    while i < pr_rest.len() {
                        match pr_rest[i].as_str() {
                            "--repo" => {
                                repo = Some(take_val(pr_rest, &mut i, "--repo").map_err(map_err)?)
                            }
                            "--remote" => {
                                remote = take_val(pr_rest, &mut i, "--remote").map_err(map_err)?
                            }
                            "--pr" => {
                                let raw = take_val(pr_rest, &mut i, "--pr").map_err(map_err)?;
                                let mut parts = Vec::new();
                                split_csv_into(&raw, &mut parts).map_err(map_err)?;
                                for p in parts {
                                    let n = p.parse::<u64>().map_err(|_| {
                                        (json_mode, format!("invalid PR number {p:?} in --pr"))
                                    })?;
                                    if n == 0 {
                                        return Err((
                                            json_mode,
                                            "PR number in --pr must be >= 1".to_string(),
                                        ));
                                    }
                                    pr_numbers.push(n);
                                }
                            }
                            "--offline" => offline = true,
                            other => {
                                return Err((
                                    json_mode,
                                    format!("unknown flag for pr sync: {other}"),
                                ))
                            }
                        }
                        i += 1;
                    }
                    Subcommand::Pr {
                        repo: require_flag(repo, "--repo", "pr sync").map_err(map_err)?,
                        action: PrAction::Sync {
                            remote,
                            pr_numbers,
                            offline,
                        },
                    }
                }
                "cluster" => {
                    let mut repo = None;
                    let mut base_ref = None;
                    let mut locked_branches = Vec::new();
                    let mut i = 0;
                    while i < pr_rest.len() {
                        match pr_rest[i].as_str() {
                            "--repo" => {
                                repo = Some(take_val(pr_rest, &mut i, "--repo").map_err(map_err)?)
                            }
                            "--base" => {
                                base_ref =
                                    Some(take_val(pr_rest, &mut i, "--base").map_err(map_err)?)
                            }
                            "--locked-branch" => {
                                let raw = take_val(pr_rest, &mut i, "--locked-branch")
                                    .map_err(map_err)?;
                                split_csv_into(&raw, &mut locked_branches).map_err(map_err)?;
                            }
                            other => {
                                return Err((
                                    json_mode,
                                    format!("unknown flag for pr cluster: {other}"),
                                ))
                            }
                        }
                        i += 1;
                    }
                    Subcommand::Pr {
                        repo: require_flag(repo, "--repo", "pr cluster").map_err(map_err)?,
                        action: PrAction::Cluster {
                            base_ref,
                            locked_branches,
                        },
                    }
                }
                "dry-run" => {
                    let mut repo = None;
                    let mut base_ref = None;
                    let mut merge_method = PrMergeMethod::Squash;
                    let mut delete_branch = false;
                    let mut locked_branches = Vec::new();
                    let mut i = 0;
                    while i < pr_rest.len() {
                        match pr_rest[i].as_str() {
                            "--repo" => {
                                repo = Some(take_val(pr_rest, &mut i, "--repo").map_err(map_err)?)
                            }
                            "--base" => {
                                base_ref =
                                    Some(take_val(pr_rest, &mut i, "--base").map_err(map_err)?)
                            }
                            "--method" => {
                                let raw = take_val(pr_rest, &mut i, "--method").map_err(map_err)?;
                                merge_method = PrMergeMethod::parse(&raw).map_err(map_err)?;
                            }
                            "--delete-branch" => delete_branch = true,
                            "--locked-branch" => {
                                let raw = take_val(pr_rest, &mut i, "--locked-branch")
                                    .map_err(map_err)?;
                                split_csv_into(&raw, &mut locked_branches).map_err(map_err)?;
                            }
                            other => {
                                return Err((
                                    json_mode,
                                    format!("unknown flag for pr dry-run: {other}"),
                                ))
                            }
                        }
                        i += 1;
                    }
                    Subcommand::Pr {
                        repo: require_flag(repo, "--repo", "pr dry-run").map_err(map_err)?,
                        action: PrAction::DryRun {
                            base_ref,
                            merge_method,
                            delete_branch,
                            locked_branches,
                        },
                    }
                }
                "apply" => {
                    let mut repo = None;
                    let mut plan_hash = None;
                    let mut approval_receipt = None;
                    let mut approved_by = None;
                    let mut base_ref = None;
                    let mut merge_method = PrMergeMethod::Squash;
                    let mut delete_branch = false;
                    let mut locked_branches = Vec::new();
                    let mut expected_head_shas = Vec::new();
                    let mut rate_limit_delay_ms = 0u64;
                    let mut i = 0;
                    while i < pr_rest.len() {
                        match pr_rest[i].as_str() {
                            "--repo" => {
                                repo = Some(take_val(pr_rest, &mut i, "--repo").map_err(map_err)?)
                            }
                            "--plan-hash" => {
                                i += 1;
                                let Some(val) = pr_rest.get(i) else {
                                    return Err((
                                        json_mode,
                                        "missing value for --plan-hash".to_string(),
                                    ));
                                };
                                plan_hash = Some(val.clone());
                            }
                            "--approval-receipt" => {
                                i += 1;
                                let Some(val) = pr_rest.get(i) else {
                                    return Err((
                                        json_mode,
                                        "missing value for --approval-receipt".to_string(),
                                    ));
                                };
                                approval_receipt = Some(val.clone());
                            }
                            "--approved-by" => {
                                approved_by = Some(
                                    take_val(pr_rest, &mut i, "--approved-by").map_err(map_err)?,
                                )
                            }
                            "--base" => {
                                base_ref =
                                    Some(take_val(pr_rest, &mut i, "--base").map_err(map_err)?)
                            }
                            "--method" => {
                                let raw = take_val(pr_rest, &mut i, "--method").map_err(map_err)?;
                                merge_method = PrMergeMethod::parse(&raw).map_err(map_err)?;
                            }
                            "--delete-branch" => delete_branch = true,
                            "--locked-branch" => {
                                let raw = take_val(pr_rest, &mut i, "--locked-branch")
                                    .map_err(map_err)?;
                                split_csv_into(&raw, &mut locked_branches).map_err(map_err)?;
                            }
                            "--expect-head-sha" => {
                                let raw = take_val(pr_rest, &mut i, "--expect-head-sha")
                                    .map_err(map_err)?;
                                expected_head_shas.push(raw);
                            }
                            "--rate-limit-delay-ms" => {
                                let raw = take_val(pr_rest, &mut i, "--rate-limit-delay-ms")
                                    .map_err(map_err)?;
                                rate_limit_delay_ms = raw.parse::<u64>().map_err(|_| {
                                    (
                                        json_mode,
                                        format!("invalid u64 for --rate-limit-delay-ms: {raw:?}"),
                                    )
                                })?;
                            }
                            other => {
                                return Err((
                                    json_mode,
                                    format!("unknown flag for pr apply: {other}"),
                                ))
                            }
                        }
                        i += 1;
                    }
                    Subcommand::Pr {
                        repo: require_flag(repo, "--repo", "pr apply").map_err(map_err)?,
                        action: PrAction::Apply {
                            plan_hash,
                            approval_receipt,
                            approved_by,
                            base_ref,
                            merge_method,
                            delete_branch,
                            locked_branches,
                            expected_head_shas,
                            rate_limit_delay_ms,
                        },
                    }
                }
                other => {
                    let msg = format!(
                        "unknown pr action {other:?} (expected sync, cluster, dry-run, or apply)"
                    );
                    return Err((json_mode, msg));
                }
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
            | Subcommand::Pr {
                action: PrAction::Apply { .. },
                ..
            }
    ) {
        waylode_lib::engine::process::run_as_user_action(|| execute_subcommand(cmd))
    } else {
        execute_subcommand(cmd)
    }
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
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let target_buf = resolve_worktree_path_for_branch(&repo, &branch, target.as_deref())
                .map_err(CommandError::into_message)?;
            let target_str = target_buf
                .to_str()
                .ok_or_else(|| "target worktree path is not valid UTF-8".to_string())?;
            let argv = add_worktree_argv(target_str, Some(&branch), base.as_deref(), false);
            let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            waylode_lib::harness::guard_command(&repo, &argv_refs)?;
            let effective_mode = CliDevmapMode::resolve(zero_copy, devmap_mode);

            // Only the inline refresh of a copied store reports an outcome.
            let mut devmap_refresh: Option<Value> = None;
            // Why a stacked (zero-copy) lane came out without a shared store.
            let mut zero_copy_refused: Option<String> = None;
            let (worktree_path, devmap_seeded, zero_copy_devmap, sparse_cone) = if !sparse
                .is_empty()
            {
                // Every git write the sparse path runs after `worktree add`
                // passes the same policy gate as the add itself.
                let mut gate = |args: &[&str]| -> Result<(), CommandError> {
                    let argv: Vec<&str> =
                        std::iter::once("git").chain(args.iter().copied()).collect();
                    waylode_lib::harness::guard_command(&repo, &argv)
                        .map(|_| ())
                        .map_err(CommandError::plain)
                };
                let created = add_sparse_worktree_zero_copy(
                    &repo,
                    target_str,
                    &branch,
                    base.as_deref(),
                    &sparse,
                    share_cache,
                    &mut gate,
                )
                .map_err(CommandError::into_message)?;
                (
                    created.path,
                    created.zero_copy_devmap,
                    created.zero_copy_devmap,
                    Some(created.materialized_cone_dirs),
                )
            } else if effective_mode == CliDevmapMode::Stacked {
                let path = add_worktree(&repo, target_str, Some(&branch), base.as_deref(), false)
                    .map_err(CommandError::into_message)?;
                let mut zc_seeded = false;
                match resolve_worktree_family(&repo, &path) {
                    Err(e) => {
                        zero_copy_refused = Some(format!(
                            "could not resolve the worktree family: {}",
                            e.into_message()
                        ));
                    }
                    Ok(family) => {
                        let selection = CacheSelection::default();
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
                let selection = CacheSelection::default();
                let engine_mode = effective_mode.to_engine_mode();
                let created = add_worktree_with_devmap(
                    &repo,
                    target_str,
                    Some(&branch),
                    base.as_deref(),
                    false,
                    share_cache.then_some(&selection),
                    true,
                    engine_mode,
                )
                .map_err(CommandError::into_message)?;
                let seeded = matches!(created.devmap, DevmapOutcome::Provisioned { .. });
                let refresh = (seeded && effective_mode == CliDevmapMode::Copy)
                    // This process exits when the command returns, and a
                    // background build would die with it.
                    .then(|| refresh_seeded_inline(&created.path));
                let current = refresh.as_ref().is_none_or(|r| r.current);
                devmap_refresh = refresh.map(|r| r.report);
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
                        &sparse,
                        &[],
                    )
                    .map_err(CommandError::into_message)?,
                )
            } else {
                None
            };

            let mut cmd_out = None;
            if let Some(cmd_str) = exec {
                #[cfg(unix)]
                let (prog, prog_args): (&str, [&str; 2]) = ("sh", ["-c", cmd_str.as_str()]);
                #[cfg(windows)]
                let (prog, prog_args): (&str, [&str; 2]) = ("cmd", ["/C", cmd_str.as_str()]);
                let mut guard_argv = vec![prog];
                guard_argv.extend_from_slice(&prog_args);
                waylode_lib::harness::guard_command(&worktree_path, &guard_argv)?;
                let output = capture_command(
                    prog,
                    &prog_args,
                    Some(Path::new(&worktree_path)),
                    Duration::from_secs(60),
                    &[],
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
                "command_output": cmd_out,
            })))
        }
        Subcommand::Switch {
            repo,
            branch,
            create,
            base,
            zero_copy,
            devmap_mode,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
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
                let target_buf = resolve_worktree_path_for_branch(&repo, &branch, None)
                    .map_err(CommandError::into_message)?;
                let target_str = target_buf
                    .to_str()
                    .ok_or_else(|| "invalid target path".to_string())?;
                let argv = add_worktree_argv(target_str, Some(&branch), base.as_deref(), false);
                let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                waylode_lib::harness::guard_command(&repo, &argv_refs)?;
                let selection = CacheSelection::default();
                let effective_mode = CliDevmapMode::resolve(zero_copy, devmap_mode);
                let created = add_worktree_with_devmap(
                    &repo,
                    target_str,
                    Some(&branch),
                    base.as_deref(),
                    false,
                    Some(&selection),
                    true,
                    effective_mode.to_engine_mode(),
                )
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
                    "devmap_seeded": devmap_seeded,
                    "devmap_refresh": refresh.map(|r| r.report),
                })));
            }
            Err(format!("worktree for branch {branch:?} does not exist"))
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
                ..Default::default()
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
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let (claim, claim_conflicts) = register_or_update_lane_with_conflicts(
                &repo,
                &agent,
                &branch,
                worktree.as_deref(),
                &sparse,
                &files,
                &symbols,
            )
            .map_err(CommandError::into_message)?;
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
        Subcommand::Radar { repo } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let radar = scan_parallel_agent_radar(&repo).map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "radar": radar,
            }))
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
            Ok(serde_json::to_value(res).map_err(|e| e.to_string())?)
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
                    waylode_lib::harness::guard_command(&repo, &remove_refs)?;
                    if reap {
                        let r = reap_processes_in_dir(Path::new(&wt.path), dry_run)
                            .map_err(CommandError::into_message)?;
                        reaped_pids.extend(r.pids_terminated);
                    }
                    if dry_run {
                        pruned.push(wt.path);
                    } else {
                        remove_worktree(&repo, &wt.path, force)
                            .map_err(CommandError::into_message)?;
                        pruned.push(wt.path);
                    }
                }
            }
            if !dry_run {
                let _ = prune_worktree(&repo);
            }
            Ok(json!({
                "ok": true,
                "dry_run": dry_run,
                "pruned_worktrees": pruned,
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
            let mut env_pairs: Vec<(&str, String)> = vec![
                ("RUSTC_WRAPPER", wrapper_str.to_string()),
                (ENV_BUILD_CACHE_DIR, cache_dir_str.to_string()),
                (LEGACY_ENV_BUILD_CACHE_DIR, cache_dir_str.to_string()),
                (ENV_WORKTREE_ROOT, wt_str.to_string()),
                (LEGACY_ENV_WORKTREE_ROOT, wt_str.to_string()),
                ("CARGO_INCREMENTAL", "0".to_string()),
            ];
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
                )?;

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
                    "{failed} of {} branch(es) failed to land onto {target_branch}",
                    final_outcomes.len()
                ));
            }
            Ok(payload)
        }
        Subcommand::Proposals {
            repo,
            action,
            branch,
            ttl_secs,
            max_per_branch,
        } => {
            waylode_lib::repository_trust::require(Path::new(&repo))
                .map_err(CommandError::into_message)?;
            let family =
                resolve_worktree_family(&repo, &repo).map_err(CommandError::into_message)?;
            let anchor = family.anchor;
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
            )?;
            let restore = waylode_lib::engine::turn_checkpoint::restore_turn_checkpoint(
                Path::new(&repo),
                Path::new(wt_str),
                &checkpoint_ref,
                force,
            )?;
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
        Subcommand::Pr { repo, action } => execute_pr(&repo, action),
    }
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
/// current; the same number waylode-mcp gives an answer that says it is incomplete.
const EXIT_INCOMPLETE: i32 = 3;

fn main() {
    waylode_lib::engine::process::run_process_as_background();
    waylode_lib::engine::process::run_process_awaiting_background_budget();
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();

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
            let incomplete = !succeeded && val["devmap_refresh"]["index_current"] == json!(false);
            if !succeeded {
                if let Some(error) = val["error"].as_str() {
                    let mut err = io::stderr().lock();
                    let _ = writeln!(err, "waylode-worktree: {error}");
                    let _ = err.flush();
                }
            }
            if !emitted {
                1
            } else if succeeded {
                0
            } else if incomplete {
                EXIT_INCOMPLETE
            } else {
                1
            }
        }
        Err(reason) => {
            emit_error(json_mode, &reason);
            1
        }
    };

    let sweep = waylode_lib::procguard::reap_all(waylode_lib::procguard::CHILD_GRACE);
    if sweep.is_complete() {
        log::info!(target: "shutdown", "{}", sweep.describe());
    } else {
        log::warn!(target: "shutdown", "{}", sweep.describe());
    }
    waylode_lib::procguard::exit(exit_code);
}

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

    struct SessionTrustGuard(String);

    impl SessionTrustGuard {
        fn grant(repo_str: &str) -> Self {
            let view = waylode_lib::repository_trust::inspect(repo_str).expect("inspect trust");
            waylode_lib::repository_trust::grant(repo_str, &view.identity, false)
                .expect("grant session trust");
            Self(repo_str.to_string())
        }
    }

    impl Drop for SessionTrustGuard {
        fn drop(&mut self) {
            let _ = waylode_lib::repository_trust::revoke(&self.0);
        }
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
                cmd: Subcommand::Proposals {
                    repo: "/tmp/repo".to_string(),
                    action: "list".to_string(),
                    branch: Some("main".to_string()),
                    ttl_secs: None,
                    max_per_branch: None,
                },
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
                cmd: Subcommand::Proposals {
                    repo: "/tmp/repo".to_string(),
                    action: "sweep".to_string(),
                    branch: None,
                    ttl_secs: Some(60),
                    max_per_branch: Some(2),
                },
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
        assert!(execute_subcommand(Subcommand::Proposals {
            repo: repo_str.clone(),
            action: "list".to_string(),
            branch: None,
            ttl_secs: None,
            max_per_branch: None,
        })
        .is_err());

        // Grant in-memory session trust (never persisted to disk) and clean up on drop.
        let _trust = SessionTrustGuard::grant(&repo_str);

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
        let listed = execute_subcommand(Subcommand::Proposals {
            repo: repo_str.clone(),
            action: "list".to_string(),
            branch: Some("main".to_string()),
            ttl_secs: None,
            max_per_branch: None,
        })
        .expect("proposals list");
        assert_eq!(listed["ok"], json!(true));
        assert_eq!(listed["proposals"].as_array().unwrap().len(), 2);

        let swept = execute_subcommand(Subcommand::Proposals {
            repo: repo_str.clone(),
            action: "sweep".to_string(),
            branch: Some("main".to_string()),
            ttl_secs: Some(3600),
            max_per_branch: Some(1),
        })
        .expect("proposals sweep");
        assert_eq!(swept["ok"], json!(true));
        assert_eq!(swept["report"]["deleted_excess"], json!(1));
        assert_eq!(swept["report"]["kept"], json!(1));

        // 3. checkpoint-restore
        std::fs::write(repo.join("base.txt"), "checkpoint-state\n").unwrap();
        let cap = waylode_lib::engine::turn_checkpoint::capture_turn_checkpoint(
            &repo_str,
            &waylode_lib::engine::turn_checkpoint::CaptureRequest {
                event: waylode_lib::engine::turn_checkpoint::TurnEvent::TurnEnd,
                session_id: Some("cli-sess"),
                label: Some("cli checkpoint"),
            },
            &waylode_lib::engine::turn_checkpoint::CaptureConfig::production(),
        );
        let cp_ref = cap.ref_name.expect("checkpoint ref");

        std::fs::write(repo.join("base.txt"), "dirty-after-checkpoint\n").unwrap();
        let no_force = execute_subcommand(Subcommand::CheckpointRestore {
            repo: repo_str.clone(),
            worktree: None,
            checkpoint_ref: cp_ref.clone(),
            force: false,
        });
        assert!(no_force.is_err());

        let forced = execute_subcommand(Subcommand::CheckpointRestore {
            repo: repo_str.clone(),
            worktree: None,
            checkpoint_ref: cp_ref.clone(),
            force: true,
        })
        .expect("checkpoint-restore --force");
        assert_eq!(forced["ok"], json!(true));
        assert_eq!(forced["restore"]["checkpoint_ref"], json!(cp_ref));
        assert_eq!(
            std::fs::read_to_string(repo.join("base.txt")).unwrap(),
            "checkpoint-state\n"
        );
        // Reset index and working tree back to HEAD before batch land checkout tests.
        run_git(repo, &["reset", "--hard", "HEAD"]);

        // 4. land-batch (two clean branches + one conflicting branch)
        run_git(repo, &["checkout", "-q", "-b", "batch/one", &base_oid]);
        std::fs::write(repo.join("one.txt"), "one\n").unwrap();
        run_git(repo, &["add", "one.txt"]);
        run_git(repo, &["commit", "-q", "-m", "one"]);

        run_git(repo, &["checkout", "-q", "-b", "batch/conflict", &base_oid]);
        std::fs::write(repo.join("base.txt"), "conflict-branch\n").unwrap();
        run_git(repo, &["add", "base.txt"]);
        run_git(repo, &["commit", "-q", "-m", "conflict"]);

        run_git(repo, &["checkout", "-q", "-b", "batch/two", &base_oid]);
        std::fs::write(repo.join("two.txt"), "two\n").unwrap();
        run_git(repo, &["add", "two.txt"]);
        run_git(repo, &["commit", "-q", "-m", "two"]);

        run_git(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("base.txt"), "conflict-main\n").unwrap();
        run_git(repo, &["add", "base.txt"]);
        run_git(repo, &["commit", "-q", "-m", "advance main"]);

        let batch = execute_subcommand(Subcommand::LandBatch {
            repo: repo_str,
            branches: vec![
                "batch/one".to_string(),
                "batch/conflict".to_string(),
                "batch/two".to_string(),
            ],
            target: Some("main".to_string()),
            squash: true,
            message: None,
            verify_in_scratch: false,
        })
        .expect("land-batch");
        assert_eq!(batch["ok"], json!(false), "batch={batch:#}");
        assert_eq!(batch["succeeded"], json!(2), "batch={batch:#}");
        assert_eq!(batch["failed"], json!(1));
        assert_eq!(batch["outcomes"][0]["ok"], json!(true));
        assert_eq!(batch["outcomes"][1]["ok"], json!(false));
        assert_eq!(batch["outcomes"][1]["error_code"], json!("conflict"));
        assert_eq!(batch["outcomes"][2]["ok"], json!(true));
        assert_eq!(run_git(repo, &["show", "main:one.txt"]), "one");
        assert_eq!(run_git(repo, &["show", "main:two.txt"]), "two");
    }

    #[test]
    fn pr_subcommand_cli_and_end_to_end_refusal_contract() {
        // 1. CLI parsing parity with Manvi/manvi/devcouncil/pr_tools.go
        let parsed = parse_cli(&[
            "pr".into(),
            "apply".into(),
            "--plan-hash".into(),
            "a".repeat(64),
            "--approval-receipt".into(),
            "rcpt-42".into(),
            "--approved-by".into(),
            "owner".into(),
            "--base".into(),
            "main".into(),
            "--method".into(),
            "rebase".into(),
            "--delete-branch".into(),
            "--locked-branch".into(),
            "release/v1,hotfix".into(),
            "--expect-head-sha".into(),
            format!("1={}", "b".repeat(40)),
            "--expect-head-sha".into(),
            format!("2={}", "c".repeat(40)),
            "--rate-limit-delay-ms".into(),
            "250".into(),
            "--repo".into(),
            "/tmp/repo".into(),
            "--json".into(),
        ])
        .expect("parse pr apply");
        match parsed {
            Invocation::Command {
                json: true,
                cmd:
                    Subcommand::Pr {
                        repo,
                        action:
                            PrAction::Apply {
                                plan_hash,
                                approval_receipt,
                                approved_by,
                                base_ref,
                                merge_method,
                                delete_branch,
                                locked_branches,
                                expected_head_shas,
                                rate_limit_delay_ms,
                            },
                    },
            } => {
                assert_eq!(repo, "/tmp/repo");
                assert_eq!(plan_hash.as_deref(), Some("a".repeat(64).as_str()));
                assert_eq!(approval_receipt.as_deref(), Some("rcpt-42"));
                assert_eq!(approved_by.as_deref(), Some("owner"));
                assert_eq!(base_ref.as_deref(), Some("main"));
                assert_eq!(merge_method, PrMergeMethod::Rebase);
                assert!(delete_branch);
                assert_eq!(locked_branches, vec!["release/v1", "hotfix"]);
                assert_eq!(expected_head_shas.len(), 2);
                assert_eq!(rate_limit_delay_ms, 250);
            }
            other => panic!("unexpected parse result: {other:?}"),
        }

        // 2. End-to-end sync --offline, cluster, dry-run, and apply fail-closed refusals
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        run_git(repo, &["init", "-q", "-b", "main"]);
        run_git(repo, &["config", "user.name", "Test"]);
        run_git(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        run_git(repo, &["add", "base.txt"]);
        run_git(repo, &["commit", "-q", "-m", "initial"]);
        let base_oid = run_git(repo, &["rev-parse", "HEAD"]);

        let repo_str = repo.to_string_lossy().to_string();
        let _trust = SessionTrustGuard::grant(&repo_str);

        // PR #1 and PR #2 have identical patches (different commit messages -> same patch-id!)
        run_git(repo, &["checkout", "-q", "-b", "pr-1", &base_oid]);
        std::fs::write(repo.join("feat.txt"), "hello world\n").unwrap();
        run_git(repo, &["add", "feat.txt"]);
        run_git(repo, &["commit", "-q", "-m", "agent A feat"]);
        let pr1_sha = run_git(repo, &["rev-parse", "HEAD"]);
        run_git(repo, &["update-ref", "refs/pull/1/head", &pr1_sha]);

        run_git(repo, &["checkout", "-q", "-b", "pr-2", &base_oid]);
        std::fs::write(repo.join("feat.txt"), "hello world\n").unwrap();
        run_git(repo, &["add", "feat.txt"]);
        run_git(repo, &["commit", "-q", "-m", "agent B duplicate feat"]);
        let pr2_sha = run_git(repo, &["rev-parse", "HEAD"]);
        run_git(repo, &["update-ref", "refs/pull/2/head", &pr2_sha]);

        run_git(repo, &["checkout", "-q", "main"]);

        // sync --offline
        let synced = execute_subcommand(Subcommand::Pr {
            repo: repo_str.clone(),
            action: PrAction::Sync {
                remote: "origin".into(),
                pr_numbers: vec![],
                offline: true,
            },
        })
        .expect("pr sync --offline");
        assert_eq!(synced["ok"], json!(true));
        assert_eq!(synced["synced_count"], json!(2));

        // cluster (PR #1 and #2 must share one patch-id cluster with #1 canonical and #2 duplicate)
        let clustered = execute_subcommand(Subcommand::Pr {
            repo: repo_str.clone(),
            action: PrAction::Cluster {
                base_ref: Some("main".into()),
                locked_branches: vec![],
            },
        })
        .expect("pr cluster");
        assert_eq!(clustered["ok"], json!(true));
        assert_eq!(clustered["cluster_count"], json!(1));
        assert_eq!(clustered["duplicate_count"], json!(1));
        assert_eq!(clustered["clusters"][0]["canonical_pr"], json!(1));
        assert_eq!(clustered["clusters"][0]["duplicate_prs"], json!([2]));

        // dry-run
        let plan = execute_subcommand(Subcommand::Pr {
            repo: repo_str.clone(),
            action: PrAction::DryRun {
                base_ref: Some("main".into()),
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
            },
        })
        .expect("pr dry-run");
        assert_eq!(plan["ok"], json!(true));
        let plan_hash = plan["plan_hash"].as_str().expect("plan_hash").to_string();
        assert_eq!(plan_hash.len(), 64);

        // apply without approval_receipt -> refused
        let no_receipt = execute_subcommand(Subcommand::Pr {
            repo: repo_str.clone(),
            action: PrAction::Apply {
                plan_hash: Some(plan_hash.clone()),
                approval_receipt: Some(String::new()),
                approved_by: None,
                base_ref: Some("main".into()),
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
                expected_head_shas: vec![],
                rate_limit_delay_ms: 0,
            },
        })
        .expect("refusal json");
        assert_eq!(no_receipt["ok"], json!(false));
        assert_eq!(
            no_receipt["refusal"]["code"],
            json!("missing_approval_receipt")
        );

        // apply with wrong plan_hash -> refused
        let bad_hash = execute_subcommand(Subcommand::Pr {
            repo: repo_str.clone(),
            action: PrAction::Apply {
                plan_hash: Some("0".repeat(64)),
                approval_receipt: Some("rcpt-ok".into()),
                approved_by: None,
                base_ref: Some("main".into()),
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
                expected_head_shas: vec![],
                rate_limit_delay_ms: 0,
            },
        })
        .expect("refusal json");
        assert_eq!(bad_hash["ok"], json!(false));
        assert_eq!(bad_hash["refusal"]["code"], json!("plan_hash_mismatch"));

        // apply with mismatched expect-head-sha -> refused
        let bad_sha = execute_subcommand(Subcommand::Pr {
            repo: repo_str,
            action: PrAction::Apply {
                plan_hash: Some(plan_hash),
                approval_receipt: Some("rcpt-ok".into()),
                approved_by: None,
                base_ref: Some("main".into()),
                merge_method: PrMergeMethod::Squash,
                delete_branch: false,
                locked_branches: vec![],
                expected_head_shas: vec![format!("1={}", "f".repeat(40))],
                rate_limit_delay_ms: 0,
            },
        })
        .expect("refusal json");
        assert_eq!(bad_sha["ok"], json!(false));
        assert_eq!(bad_sha["refusal"]["code"], json!("head_sha_mismatch"));
    }
}
