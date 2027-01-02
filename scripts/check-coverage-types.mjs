#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Bidirectional type-drift checker for the coverage IPC payload structs.
 *
 * The IPC contract checker (check-ipc-contract.mjs) only verifies command
 * NAMES; struct fields can drift silently until a runtime crash or a silently
 * undefined render. This parses the Rust serde payload structs in
 * src-tauri/src/analyzer/coverage.rs and their TS twins in
 * src/lib/coverage/types.ts, then fails on either direction of drift:
 *
 *   (a) a Rust field with no TS property (TS reads `undefined` for it), or
 *   (b) a TS property with no Rust field (Rust never sends it).
 *   (c) a shared field whose normalized wire type or backend-required
 *       presence no longer agrees.
 *
 * SCOPE: see CONTRACTS below for exactly what is checked — 252 contracts over
 * 709 structs, spanning both wire surfaces: command returns and event payloads.
 * Enums are still skipped here and covered separately, by
 * scripts/enum-variant-contract.test.ts. That is most, not all, of the named types crossing the IPC
 * boundary: the ones still missing declare their TypeScript interface inside a
 * component rather than a module, so there is no single file to point this at.
 * "Type contract holds" means the listed contracts hold. The remaining gap is
 * named in the CONTRACTS docstring rather than left for a reader to assume
 * away; PullRequestInfo is pinned separately in
 * scripts/pr-timing-contract.test.ts for the same reason.
 *
 * Serde awareness: per-field `#[serde(rename = "x")]` changes the wire name
 * and is honored; `#[serde(skip)]` drops the field from the wire; a checked
 * struct carrying `rename_all` is refused loudly unless it is "snake_case"
 * (identity for these snake_case idents). Enums are not part of this contract
 * and are skipped entirely — including rename_all-carrying enums like
 * CoverageFormat.
 *
 * Exit codes: 0 contract holds · 1 contract violation · 2 internal error.
 *
 * Flags (all optional, used by the tests to simulate drift on scratch copies):
 *   --rust <path>  alternate coverage.rs to parse
 *   --ts <path>    alternate types.ts to parse
 */
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { alignRows } from "./columns.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_RUST_SOURCE = path.join(REPO_ROOT, "src-tauri", "src", "analyzer", "coverage.rs");
export const DEFAULT_TS_SOURCE = path.join(REPO_ROOT, "src", "lib", "coverage", "types.ts");

export const TERMINAL_RUST_SOURCE = path.join(REPO_ROOT, "src-tauri", "src", "terminal", "mod.rs");
export const TERMINAL_TS_SOURCE = path.join(REPO_ROOT, "src", "lib", "terminal", "runResult.ts");

/**
 * `TerminalRunResult` is the payload every command-running panel reads, and it
 * had no gate at all: it was declared three separate times in TypeScript
 * (twice named, once inlined anonymously at an `invoke` call), so a Rust field
 * rename would surface as a silently `undefined` property in whichever panels
 * had not been updated. It is now declared once and checked here.
 */
export const TERMINAL_STRUCTS = Object.freeze([
  "TerminalRunResult",
  "TerminalSpawned",
  "TerminalExitPayload",
  "TerminalContext",
  "TerminalListing",
  "AgentArtifactRead",
]);

/**
 * The Rust structs whose serialized shape the frontend depends on, and the
 * TS interfaces that must mirror them field-for-field.
 */
export const CHECKED_STRUCTS = Object.freeze([
  "CoverageTotals",
  "CoverageFamilyStatus",
  "CoverageArtifact",
  "FileCoverageSummary",
  "CoveredLine",
  "FileCoverage",
  "CoverageLanguageSplit",
  "CoverageScanLimit",
  "CoverageReport",
]);

/**
 * Every Rust serde struct that crosses IPC and has a TypeScript twin, paired
 * with the module each side lives in.
 *
 * The two original entries (coverage, terminal) were the two contracts that
 * had already drifted. The rest were added once the checker stopped reporting
 * false drift on module-qualified type paths, `skip_serializing_if`-omitted
 * options, and `rename_all = "camelCase"` — limitations that, not coincidence,
 * were exactly what the uncovered types happened to use.
 *
 * A struct with no entry here is unchecked. That is a real gap, not an
 * implicit assertion of safety, and it is enumerated with a reason for each
 * type in scripts/ipc-type-coverage-contract.test.ts — so a newly added IPC
 * payload cannot join the unchecked set without someone saying so.
 *
 * Every type that was declared inside a component, or mirrored there under a
 * different name, has been moved into a module and listed here. What remains
 * unchecked is only what no caller consumes: payloads returned by the commands
 * in check-ipc-contract's ORPHAN_ALLOWLIST, which have no TypeScript type to
 * compare against because nothing invokes them.
 */
/** @param {...string} parts */
const rust = (...parts) => path.join(REPO_ROOT, "src-tauri", "src", ...parts);
/** @param {...string} parts */
const ts = (...parts) => path.join(REPO_ROOT, "src", "lib", ...parts);

export const CONTRACTS = Object.freeze([
  { label: "global-hygiene", rustPath: rust("storage", "hygiene", "global.rs"), tsPath: ts("storage", "hygiene", "globalTypes.ts"), structs: ["ReclaimScopes", "CloneBudget", "CleanerConfig", "CleanerCandidate", "CleanerInventory", "CleanerItem", "CleanerRun", "CleanerState"] },
  { label: "agent-scratch", rustPath: rust("storage", "hygiene", "agent.rs"), tsPath: ts("storage", "hygiene", "globalTypes.ts"), structs: ["KeptItem", "LeakedTemp"] },
  { label: "stale-worktrees", rustPath: rust("storage", "stale_worktrees.rs"), tsPath: ts("storage", "staleWorktreeTypes.ts"), structs: ["StaleWorktree", "StaleWorktreeReport"] },
  { label: "hygiene", rustPath: rust("storage", "hygiene", "mod.rs"), tsPath: ts("storage", "hygiene", "types.ts"), structs: ["CacheEntry", "CacheInventory", "HygienePlan", "HygieneOutcome"] },
  { label: "workbench", rustPath: rust("workbench.rs"), tsPath: ts("workbench", "client.ts"), structs: ["WorkbenchError"] },
  // Installed mods (`cmd_mods_*`): the Mods pane and the consent card read the
  // content hash, size and preview, and a renamed field would make a mod look
  // approved when it is not.
  { label: "mods", rustPath: rust("mods", "registry.rs"), tsPath: ts("mods", "types.ts"), structs: ["ModsSnapshot", "InstalledModView"] },
  // Structured file previews (`cmd_get_file_preview`): the variants of the
  // tagged `FilePreview`, whose Rust side is the headless explorer crate.
  { label: "file-preview", rustPath: rust("..", "crates", "waylode-explorer", "src", "formats", "mod.rs"), tsPath: ts("files", "preview", "types.ts"), structs: ["TablePreview", "NotebookPreview", "NotebookCell", "NotebookOutput", "ArchivePreview", "ArchiveEntry"] },
  // Language guards (`cmd_check_language_guards`): offsets drive the one-step fix.
  { label: "language-guards", rustPath: rust("..", "crates", "waylode-explorer", "src", "guards.rs"), tsPath: ts("files", "guards", "types.ts"), structs: ["GuardReport", "GuardFinding", "GuardFix"] },
  // One file's commits (`cmd_get_file_history`): paths and revisions a version is opened by.
  { label: "file-history", rustPath: rust("engine", "file_commits.rs"), tsPath: ts("files", "history", "types.ts"), structs: ["FileHistoryEntry", "FileHistoryPage"] },
  // Declarative VS Code extensions (`cmd_vscode_extensions_*`): what one
  // contributes, and the consent state the person enables it by.
  { label: "vscode-contributions", rustPath: rust("..", "crates", "waylode-explorer", "src", "vscode", "mod.rs"), tsPath: ts("vscode", "types.ts"), structs: ["ExtensionContributions", "ExtensionTheme", "ExtensionSnippet", "ExtensionLanguage"] },
  { label: "vscode-extensions", rustPath: rust("vscode_ext", "mod.rs"), tsPath: ts("vscode", "types.ts"), structs: ["ExtensionsSnapshot", "InstalledExtensionView"] },
  { label: "lfs", rustPath: rust("engine", "lfs.rs"), tsPath: ts("repos", "lfs.ts"), structs: ["LfsObjectPreview", "RepoTaskProgressEvent", "LfsTrackRule", "LfsTrackedFile", "LfsLock", "LfsStatusReport", "LfsLocksReport"] },
  { label: "attempt-review", rustPath: rust("workbench", "review.rs"), tsPath: ts("workbench", "attemptReview.ts"), structs: ["AttemptReview"] },
  { label: "auto-verify", rustPath: rust("workbench", "auto_verify.rs"), tsPath: ts("workbench", "autoVerify.ts"), structs: ["AutoVerifyView"] },
  { label: "manvi-pr-review", rustPath: rust("github", "manvi_review.rs"), tsPath: ts("github", "manviReview.ts"), structs: ["ManviReviewTarget", "ManviReviewFinding", "ManviReviewComment", "ManviReviewDegradation", "ManviReviewAttestation", "ManviReviewOmission", "ManviReview"] },
  { label: "attempt-ai-review", rustPath: rust("workbench", "attempt_ai_review.rs"), tsPath: ts("workbench", "attemptAiReview.ts"), structs: ["AttemptAiReview"] },
  { label: "ai-review-route", rustPath: rust("tool_config.rs"), tsPath: ts("workbench", "attemptAiReview.ts"), structs: ["AiReviewRoute"] },
  { label: "verify-status", rustPath: rust("workbench", "verify_status.rs"), tsPath: ts("workbench", "verifyStatus.ts"), structs: ["PostedVerifyStatus"] },
  { label: "coverage", rustPath: DEFAULT_RUST_SOURCE, tsPath: DEFAULT_TS_SOURCE, structs: CHECKED_STRUCTS },
  { label: "diff-coverage", rustPath: rust("analyzer", "diff_coverage.rs"), tsPath: DEFAULT_TS_SOURCE, structs: ["ChangedFileCoverage", "DiffCoverageSummary"] },
  { label: "terminal", rustPath: TERMINAL_RUST_SOURCE, tsPath: TERMINAL_TS_SOURCE, structs: TERMINAL_STRUCTS },
  // Whether Claude Code saved a hosted conversation (`cmd_terminal_conversations`):
  // Resume is offered only when `transcript` reads "found".
  { label: "conversation-transcript", rustPath: rust("workbench", "conversation.rs"), tsPath: ts("terminal", "transcripts.ts"), structs: ["ConversationTranscript"] },
  // Which process holds the terminals (`cmd_terminal_backend`): the quit
  // dialog asks whether to leave sessions running only when it reads "host".
  { label: "terminal-backend", rustPath: TERMINAL_RUST_SOURCE, tsPath: ts("terminal", "quitChoice.ts"), structs: ["TerminalBackendStatus"] },
  // A mass external-signal death, on the `terminal-incident` event and in
  // `cmd_terminal_incidents`. The offer to resume the dead sessions and the
  // Health list both read it, and `sender` is what keeps "who killed them"
  // from becoming "nobody did" when a field is renamed.
  { label: "terminal-incident", rustPath: rust("terminal", "incident.rs"), tsPath: ts("terminal", "incident.ts"), structs: ["TerminalIncidentPayload", "Sender"] },
  // Durable per-tab session ledger (`terminal-session-ledger` event and
  // `cmd_terminal_session_ledger*` / typed `cmd_terminal_spawn` resume arg).
  { label: "terminal-session-ledger", rustPath: rust("terminal", "session_ledger.rs"), tsPath: ts("terminal", "sessionLedger.ts"), structs: ["TerminalResume", "SessionLedgerOffer", "SessionLedgerView", "SessionReopenCheck"] },
  { label: "ai", rustPath: rust("ai", "mod.rs"), tsPath: ts("stores", "harnessStore.ts"), structs: ["AiGeneration", "AiStatus"] },
  { label: "ai-review", rustPath: rust("ai", "review.rs"), tsPath: ts("diff", "aiReview.ts"), structs: ["AiReview", "AiReviewFinding"] },
  // Apple Intelligence crosses IPC as four structs, and the error is one of
  // them on purpose: the frontend branches on `code`, so a rename there would
  // silently turn "busy" into an unrecognized failure.
  { label: "apple-intelligence", rustPath: rust("ai", "apple.rs"), tsPath: ts("ai", "appleIntelligence.ts"), structs: ["AppleIntelligenceStatus", "AppleIntelligenceRequest", "AppleIntelligenceDraft", "AppleIntelligenceError"] },
  { label: "harness", rustPath: rust("harness", "mod.rs"), tsPath: ts("stores", "harnessStore.ts"), structs: ["HarnessStatus"] },
  { label: "policy", rustPath: rust("harness", "policy.rs"), tsPath: ts("stores", "harnessStore.ts"), structs: ["PolicyVerdict"] },
  // Mavi (agent conversations): the host's per-thread summary drives the rail
  // and the Live pulse strip, and the replay is how a page that mounts late
  // catches up. A renamed field here would read as a thread that never ends.
  { label: "mavi-session", rustPath: rust("mavi", "session.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviSummary", "MaviEntry", "MaviMcpActionResult"] },
  { label: "mavi-resume", rustPath: rust("mavi", "usage_limit.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviResume"] },
  { label: "mavi", rustPath: rust("mavi", "mod.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviReplay", "MaviFileDiff", "MaviHistory"] },
  { label: "mavi-ssh", rustPath: rust("mavi", "ssh.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviProbe", "MaviRemoteFileList", "MaviRemoteFilePreview"] },
  // What forgetting a thread closed (`cmd_mavi_close_thread_children`): the
  // thread's terminal children stopped, and the protected ones left running.
  { label: "mavi-thread-children", rustPath: rust("commands", "terminals.rs"), tsPath: ts("mavi", "childTabs.svelte.ts"), structs: ["MaviThreadChildrenClosed"] },
  // Asked before a terminal tab is ended to move its conversation into Mavi:
  // "elsewhere" must never read as "found", or the tab ends for nothing.
  // Work a thread handed to other threads (`cmd_mavi_delegat*` and the
  // `mavi-delegation` event). `impact_available`, `run_full_suite` and `review`
  // are how the page says "unknown" and "not verified": a field read under a
  // stale name would show unread work as clean.
  { label: "mavi-delegation", rustPath: rust("delegation.rs"), tsPath: ts("mavi", "delegation.ts"), structs: ["DelegationReview", "DelegationOverlap", "DelegationScope", "DelegationOutcome", "DelegationRecord", "Delegation", "DelegateRequest", "DelegateAgent", "DelegateOption", "DelegationList"] },
  { label: "mavi-history", rustPath: rust("mavi", "history.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviConversationCheck"] },
  { label: "mavi-message-search", rustPath: rust("mavi", "message_search.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviMessageHit", "MaviUnreadThread", "MaviMessageSearch"] },
  // The model a person is asked to agree to pay for before a Manvi thread starts.
  { label: "mavi-manvi", rustPath: rust("mavi", "manvi.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviManviStatus"] },
  { label: "mavi-commands", rustPath: rust("mavi", "commands.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviProjectCommand"] },
  { label: "mavi-mcp", rustPath: rust("mavi", "mcp.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviMcpContext", "MaviMcpWorkspaceServer"] },
  { label: "mavi-allowlist", rustPath: rust("mavi", "allowlist.rs"), tsPath: ts("mavi", "types.ts"), structs: ["SessionRulePreview", "SessionRule"] },
  { label: "mavi-summary", rustPath: rust("mavi", "summary.rs"), tsPath: ts("mavi", "types.ts"), structs: ["MaviWorkSummary"] },
  { label: "ledger", rustPath: rust("ledger", "mod.rs"), tsPath: ts("ledger", "types.ts"), structs: ["LedgerEvent", "LedgerStatus", "LedgerAppended", "LedgerSync"], flattenFrom: rust("ledger", "freshness.rs") },
  // Flattened into `LedgerStatus`, and the `ledger_freshness` of a change context.
  { label: "ledger-freshness", rustPath: rust("ledger", "freshness.rs"), tsPath: ts("ledger", "types.ts"), structs: ["Freshness", "CatchUpSummary"] },
  { label: "ingest", rustPath: rust("ingest", "mod.rs"), tsPath: ts("ingest", "types.ts"), structs: ["CatchUp"] },
  { label: "grants", rustPath: rust("grants", "mod.rs"), tsPath: ts("grants", "types.ts"), structs: ["Grant", "Grantor", "GrantScope", "GrantView"] },
  { label: "local-scan", rustPath: rust("harness", "protocol.rs"), tsPath: ts("ai", "scan.ts"), structs: ["ScanModel", "ScanServer", "ScanResult"] },
  { label: "tasks", rustPath: rust("tasks", "mod.rs"), tsPath: ts("tasks", "types.ts"), structs: ["TaskScope", "TaskLease", "TaskEvidence", "TaskGap", "DevCouncilRun", "TaskView"] },
  { label: "ops", rustPath: rust("ops.rs"), tsPath: ts("ops", "model.ts"), structs: ["BranchCleanupCandidate", "BranchCleanupPlan", "CommitReviewReport", "TagCleanupPlan", "TagCleanupEntry"] },
  { label: "release", rustPath: rust("commands", "refs.rs"), tsPath: ts("ops", "model.ts"), structs: ["ReleasePublishResult"] },
  { label: "op-log", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("ops", "model.ts"), structs: ["OpRefEntry", "OpSnapshotSummary", "OpSnapshotList", "OpUndoExpectation", "OpRefSince", "OpUndoPlan", "OpUndoOutcome", "LatestOpSnapshot"] },
  // The Diff view's history rail: a comparison's file list (whose `truncated`
  // is what keeps a cut list from passing as whole) and a commit's git note
  // (whose `note: null` is a measured "no note", never a failed read).
  { label: "diff-compare", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("diff", "compareTypes.ts"), structs: ["CompareFiles", "CommitBody", "CommitNote"] },
  // The doc vault's coverage honesty (`notScanned` is what says a search or a
  // rename did not see every note) and a rename's per-file results, which are
  // how a partial rename is told apart from a complete one.
  { label: "docs-vault", rustPath: rust("docs", "mod.rs"), tsPath: ts("docs", "client.ts"), structs: ["DocsStatus", "BrokenLink"] },
  { label: "docs-rename", rustPath: rust("docs", "rename.rs"), tsPath: ts("docs", "client.ts"), structs: ["DocRenameOutcome", "DocRenameFailure"] },
  // The envelope on every gated command: `policy` travels with `output` so the
  // UI can tell an approved action from one that ran with no gate available.
  // Renaming either field would have broken 33 commands at once, silently.
  { label: "guarded", rustPath: rust("commands", "policy.rs"), tsPath: ts("stores", "harnessStore.ts"), structs: ["Guarded", "GuardedOp"] },
  { label: "branches", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("branches", "types.ts"), structs: ["BranchInfo", "TagInfo", "TagList"] },
  { label: "commits", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("stores", "graphStore.ts"), structs: ["CommitDetails", "CommitFileChange"] },
  { label: "graph", rustPath: rust("graph", "assemble.rs"), tsPath: ts("stores", "graphStore.ts"), structs: ["CommitGraphPayload"] },
  { label: "graph-slice", rustPath: rust("graph", "session_cache.rs"), tsPath: ts("stores", "graphStore.ts"), structs: ["CrossingEdge", "CommitGraphSlice"] },
  { label: "refs", rustPath: rust("graph", "refs.rs"), tsPath: ts("stores", "graphStore.ts"), structs: ["RefDecoration"] },
  { label: "stack", rustPath: rust("stack", "stack_tree.rs"), tsPath: ts("stack", "types.ts"), structs: ["StackHierarchyPayload", "StackedBranchNode", "BranchAncestryChain"] },
  { label: "status", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("repos", "storeTypes.ts"), structs: ["FileStatus", "BranchStatsReport", "DiffPayload", "IndexFlaggedFile"] },
  { label: "sparse-checkout", rustPath: rust("engine", "sparse_checkout.rs"), tsPath: ts("repos", "sparseCheckout.ts"), structs: ["SparseCheckoutStatus"] },
  { label: "file-content", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("files", "types.ts"), structs: ["BlameLine", "FileBlob"] },
  { label: "asset", rustPath: rust("asset", "mod.rs"), tsPath: ts("files", "assets.ts"), structs: ["AssetFact", "AssetEntry", "AssetListing", "AssetInspection"] },
  { label: "folder-browse", rustPath: rust("engine", "folder_browse.rs"), tsPath: ts("files", "explorerFolder.ts"), structs: ["ResolvedPathTarget", "FolderFileListing"] },
  { label: "file-write", rustPath: rust("engine", "git_cli.rs"), tsPath: ts("files", "types.ts"), structs: ["SavedFile"] },
  { label: "markdown-render", rustPath: rust("markdown", "mod.rs"), tsPath: ts("files", "markdevRender.ts"), structs: ["RenderedMarkdown", "MarkdownHeading", "FrontmatterField"] },
  { label: "language-detect", rustPath: rust("analyzer", "language.rs"), tsPath: ts("files", "types.ts"), structs: ["LanguageInfo"] },
  { label: "reflog", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("branches", "types.ts"), structs: ["ReflogEntry", "ResetPreview", "PreviewCommit"] },
  { label: "worktrees", rustPath: rust("engine", "worktree.rs"), tsPath: ts("branches", "types.ts"), structs: ["WorktreeInfo", "WorktreeCreated", "MergeTeardownResult", "WorktreeRemoval"] },
  // The pull request opened in its own worktree: `update_error` decides whether
  // the notice says the branch is the pull request head.
  { label: "worktree-move", rustPath: rust("engine", "worktree_move.rs"), tsPath: ts("worktrees", "relocate.ts"), structs: ["Relocation", "Place", "NotFollowed", "MovedByHand", "RepairPreview"] },
  { label: "pr-worktree", rustPath: rust("github", "pr_worktree.rs"), tsPath: ts("github", "prActions.ts"), structs: ["PrWorktreeOpened"] },
  // The hooks file as the approval dialog shows it: `approved` decides whether
  // the panel offers to approve, so a renamed field would read as unapproved.
  { label: "worktree-hooks", rustPath: rust("engine", "worktree_hooks.rs"), tsPath: ts("branches", "types.ts"), structs: ["WorktreeHooksPreview", "WorktreeHooksConfig"] },
  // A commit refused for want of an identity offers to set one from these;
  // a renamed field would prefill nothing and look like "no identity".
  { label: "git-identity", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("repos", "gitPreflight.ts"), structs: ["GitIdentity"] },
  // Where a clone would land: a renamed `problem` would show a destination that
  // cannot take the clone as free.
  { label: "clone-destination", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("repos", "cloneDestination.ts"), structs: ["CloneDestinationPreview"] },
  { label: "git-preflight", rustPath: rust("engine", "git_cli", "preflight.rs"), tsPath: ts("repos", "gitPreflight.ts"), structs: ["GitPreflight"] },
  { label: "insights", rustPath: rust("insights", "mod.rs"), tsPath: ts("insights", "types.ts"), structs: [
    "WorktreeSummary", "AgentKindCount", "AgentSummary", "WorktreeFacet", "ChangesFacet",
    "LiveSession", "LiveSessionNode", "LiveWorktree", "LiveKindStatus", "LiveSessionFacet", "SharedWorktree",
    "CollisionParty", "CollisionItem", "CollisionRisk", "InsightsSnapshot", "StageTimings",
    "ChangedFile", "ActiveChanges", "ChangeContext", "McpToolInfo", "McpInfo",
  ] },
  // `gitpulse_merge_conflicts`: an agent branches on `ok`, `truncated` and the
  // counts to tell a floor from the whole, so a renamed field would read as a
  // clean, complete answer. `MergeCandidate` (the `verdict` of each pair) is an
  // enum, covered by scripts/enum-variant-contract.test.ts.
  { label: "merge-conflicts", rustPath: rust("insights", "merge_conflicts.rs"), tsPath: ts("insights", "types.ts"), structs: ["MergeConflicts", "PairVerdict"] },
  { label: "remote-lanes", rustPath: rust("insights", "remote_lanes.rs"), tsPath: ts("insights", "types.ts"), structs: ["RemoteBranches", "RemoteBranch"] },
  // The Fleet grid's two wire surfaces. The metrics row is the one that must
  // not drift: every field is nullable ON PURPOSE — a null value with a null
  // timestamp is "never scanned", and a field that silently became
  // non-optional would render that as a measured zero on every row.
  { label: "fleet", rustPath: rust("insights", "mod.rs"), tsPath: ts("fleet", "types.ts"), structs: ["FleetRepoFacet", "FleetSnapshot", "FleetCommitStats"] },
  { label: "fleet-metrics", rustPath: rust("ledger", "mod.rs"), tsPath: ts("fleet", "types.ts"), structs: ["FleetMetrics", "FleetMetricsInput", "FleetLanguageStat"] },
  { label: "languages", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("language", "barStats.ts"), structs: ["LanguageStatsReport", "RepoLanguageStat"] },
  { label: "repo", rustPath: rust("engine", "git_cli.rs"), tsPath: ts("repos", "storeTypes.ts"), structs: ["ResolvedRepo"] },
  // On-device drafting availability. The tagged `state` union is what keeps an
  // ineligible Mac, a switched-off setting and a bridge-less build apart, so a
  // drift here would collapse three different answers into one message.
  { label: "apple intelligence", rustPath: rust("ai", "apple.rs"), tsPath: ts("ai", "appleIntelligence.ts"), structs: ["AppleIntelligenceStatus"] },
  // Which host this is, and which natively-gated features compiled in. A
  // renamed capability field would read as `undefined` in the frontend — falsy
  // — hiding a feature on a host that supports it, with nothing to notice.
  { label: "host platform", rustPath: rust("host_platform.rs"), tsPath: ts("platform.ts"), structs: ["HostPlatform"] },
  // What the two opt-in rendering switches ended up as. `active` is observed,
  // so a renamed field reading as `undefined` would turn a refusal into an
  // absent answer instead of a reason in Diagnostics.
  { label: "native rendering", rustPath: rust("native_rendering.rs"), tsPath: ts("desktop", "nativeRendering.ts"), structs: ["FlagStatus", "NativeRenderingStatus"] },
  { label: "repository trust", rustPath: rust("repository_trust.rs"), tsPath: ts("repos", "repositoryTrust.ts"), structs: ["TrustPreview"] },
  { label: "ci-local", rustPath: rust("ci_local.rs"), tsPath: ts("github", "types.ts"), structs: ["CiLocalReport"] },
  { label: "workflows", rustPath: rust("github", "actions.rs"), tsPath: ts("github", "types.ts"), structs: ["WorkflowsReport", "FailedRunJob", "FailedRunJobsReport"] },
  { label: "github", rustPath: rust("github", "mod.rs"), tsPath: ts("github", "types.ts"), structs: ["GitHubContext", "PullRequestInfo", "PullRequestPage", "WorkflowRunInfo", "GitHubRunsReport", "PullRequestCheckRun", "CheckRunAnnotation", "CheckRunAnnotationsReport", "PrBranchProtectionSummary", "PullRequestDetail", "PullRequestDiff", "PullRequestFileEntry", "PullRequestFilesPage", "PullRequestFileDiff", "PullRequestCommit", "PullRequestCommitsReport", "PullRequestCompare", "PullRequestFileContent", "PullRequestReviewComment", "PullRequestTimelineItem", "PullRequestTimelinePage", "PullRequestReviewThread", "PullRequestThreadsReport", "PullRequestFileViewed", "PullRequestViewedFiles", "IssueTextInfo", "PullRequestSearch", "GitHubWriteTarget", "PrTemplateInfo", "PrDraftSuggestion", "CrossRepoPrItem", "CrossRepoPrInbox"] },
  { label: "github-review-requests", rustPath: rust("github", "inbox_sync.rs"), tsPath: ts("github", "types.ts"), structs: ["ReviewRequest", "ReviewRequestInbox"] },
  { label: "github-pr-preflight", rustPath: rust("github", "pr_preflight.rs"), tsPath: ts("github", "types.ts"), structs: ["PrPreflightCiNote", "PrPreflightMergeability", "PrPreflightReport"] },
  { label: "github-pr-order", rustPath: rust("github", "pr_order.rs"), tsPath: ts("github", "types.ts"), structs: ["PrConflictPair", "PrDependencyEdge", "PrOrderEntry", "PrOrderReport"] },
  { label: "github-pr-orchestrate", rustPath: rust("github", "orchestrate.rs"), tsPath: ts("github", "types.ts"), structs: ["PrExecutionRefusal", "PrSyncResult", "PrRefEntry", "PrListResult", "PrAdvisoryCluster", "PrPatchCluster", "PrClusterResult", "PrPlanAction", "PrDryRunPlan", "PrExecutedAction", "PrExecuteResult"] },
  { label: "github-pr-coordinator", rustPath: rust("github", "pr_coordinator.rs"), tsPath: ts("github", "types.ts"), structs: ["FailedCheckStep", "CheckLogStep", "CheckRunLogsReport"] },
  // Firebase deployment state. `RolloutCommit.hash` is the join key to local
  // history, so a rename there would silently stop every commit matching and
  // render as "nothing is deployed" rather than as an error.
  { label: "firebase", rustPath: rust("firebase", "mod.rs"), tsPath: ts("firebase", "types.ts"), structs: ["FirebaseStatus", "FirebaseCliProbe", "FirebaseProjectAlias", "FirebaseCapability"] },
  { label: "firebase-apphosting", rustPath: rust("firebase", "apphosting.rs"), tsPath: ts("firebase", "types.ts"), structs: ["FirebaseRolloutsReport", "FirebaseBackendsReport", "RolloutInfo", "RolloutCommit", "BackendInfo", "RolloutCreateOutcome"] },
  // What a Firebase call did and why it failed, as the panel's diagnostics and
  // "Copy diagnostics" read it. `kind` drives the failure notice and
  // `exit_code: null` is "no exit observed", so a rename in either would turn
  // a classified failure into an unlabelled one.
  { label: "firebase-diagnose", rustPath: rust("firebase", "diagnose.rs"), tsPath: ts("firebase", "types.ts"), structs: ["FirebaseFailure", "FirebaseAttempt", "FirebaseAccount"] },
  { label: "author-avatars", rustPath: rust("github", "avatars.rs"), tsPath: ts("authors", "githubAvatars.ts"), structs: ["AuthorAvatarReport", "AuthorAvatar"] },
  { label: "dependabot", rustPath: rust("github", "mod.rs"), tsPath: ts("health", "types.ts"), structs: ["DependabotReport"] },
  { label: "code-scanning", rustPath: rust("github", "mod.rs"), tsPath: ts("health", "types.ts"), structs: ["CodeScanningReport", "CodeScanningAlertInfo"] },
  { label: "deps", rustPath: rust("analyzer", "deps.rs"), tsPath: ts("health", "types.ts"), structs: ["DepsHealthReport"] },
  // The Secrets panel. `completeness` and `findings_unreadable` are what keep
  // a partial or lossy scan from rendering as clean; a rename on either side
  // would read as `undefined`, which the parser maps to "unverified" / 0.
  { label: "secrets", rustPath: rust("secrets", "parse.rs"), tsPath: ts("secrets", "types.ts"), structs: ["SecretsReport", "SecretFinding", "SecretSkip"] },
  { label: "word-diff", rustPath: rust("diff", "word_diff.rs"), tsPath: ts("diff", "wordDiff.ts"), structs: ["IntraLineDiff"] },
  { label: "conflict", rustPath: rust("diff", "conflict.rs"), tsPath: ts("diff", "conflict.ts"), structs: ["ConflictDocument", "ConflictChunk"] },
  { label: "conflict-session", rustPath: rust("diff", "conflict_session.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["ConflictSnapshot", "ConflictStage", "ConflictSaveRequest", "ConflictSaveOutcome"] },
  { label: "conflict-bulk-mergetool", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["MergetoolConfig", "BulkResolveFileError", "BulkResolveConflictsOutcome"] },
  // The trusted-folder settings pane. `refused` and `live` are what keep a
  // folder that cannot be trusted, or one that was replaced, from reading as
  // approved; a rename on either side would read as `undefined`.
  { label: "trusted-folder", rustPath: rust("repository_trust", "folder.rs"), tsPath: ts("repos", "trustedFolders.ts"), structs: ["FolderPreview", "FolderListing", "FolderList"] },
  { label: "storage", rustPath: rust("storage", "mod.rs"), tsPath: ts("storage", "types.ts"), structs: ["StorageReport", "ScanStats"] },
  // The commit-graph census inside StorageReport. `unknown` and the nullable
  // facts are what keep "could not check" from rendering as "missing".
  { label: "commit-graph", rustPath: rust("storage", "commit_graph.rs"), tsPath: ts("storage", "types.ts"), structs: ["CommitGraphReport", "CommitGraphWritePlan", "CommitGraphWriteOutcome"] },
  // The repository tuning census and its apply plan inside StorageReport. The
  // nullable facts keep "could not read" from rendering as "not registered" or
  // "no MIDX"; the plan's argv/scope/undo is what the person confirms.
  { label: "repo-tuning", rustPath: rust("storage", "repo_tuning.rs"), tsPath: ts("storage", "types.ts"), structs: ["MaintenanceState", "ObjectPressure", "IndexInfo", "TuningKeyValue", "WorktreeFamily", "RepoTuningReport"] },
  { label: "repo-tuning-advice", rustPath: rust("storage", "repo_tuning", "advice.rs"), tsPath: ts("storage", "types.ts"), structs: ["TuningOffer", "TuningAdvice", "TuningWrite", "TuningStep", "TuningPlan", "TuningStepResult", "TuningOutcome"] },
  { label: "pulse", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("pulse", "types.ts"), structs: ["PulseReport", "PulseCommitSummary", "PulseFileChurn", "PulseExtensionChurn", "AuthorOwnership", "OrphanedFile", "CodeAgeDistribution", "KnowledgeReport", "AreaCoverage", "DoraReport"] },
  { label: "commit-signature", rustPath: rust("engine", "commit_signature.rs"), tsPath: ts("pulse", "types.ts"), structs: ["CommitSignatureCheck"] },
  { label: "pulse-snapshots", rustPath: rust("ledger", "mod.rs"), tsPath: ts("pulse", "types.ts"), structs: ["PulseSnapshotInput", "PulseSnapshotEntry"] },
  { label: "updates", rustPath: rust("desktop", "updater.rs"), tsPath: ts("updates", "updateCheck.ts"), structs: ["UpdateCheck"] },
  // Agent-session notifications. Three files because the envelope, the
  // counters and the saved preferences each live with the thing that owns
  // them; one TypeScript module mirrors all three. The counters matter most:
  // the panel subtracts and sums them to say what was suppressed and what was
  // lost, so a field that silently read as undefined would report zero — the
  // exact "a check that did not run looks like one that passed" shape this
  // subsystem exists to avoid.
  { label: "session-alerts", rustPath: rust("commands", "app.rs"), tsPath: ts("stores", "sessionAlertsStore.ts"), structs: ["SessionAlertsView"] },
  { label: "session-alert-status", rustPath: rust("alerts", "mod.rs"), tsPath: ts("stores", "sessionAlertsStore.ts"), structs: ["SessionAlertStatus"] },
  // What an agent stood asking for while no page listened. A renamed field
  // here would replay every waiting agent as asking nothing.
  { label: "session-attention-standing", rustPath: rust("alerts", "mod.rs"), tsPath: ts("terminal", "sessionActivity.ts"), structs: ["StandingAttention"] },
  { label: "settings-folder", rustPath: rust("settings_folder.rs"), tsPath: ts("settings", "folderSync.ts"), structs: ["SettingsFolderStatus", "SettingsFolderCommit"] },
  { label: "session-alert-settings", rustPath: rust("tool_config.rs"), tsPath: ts("stores", "sessionAlertsStore.ts"), structs: ["SessionAlertSettings"] },
  { label: "lappi", rustPath: rust("lappi", "mod.rs"), tsPath: ts("stores", "lappiStore.ts"), structs: ["LappiView"] },
  { label: "lappi-settings", rustPath: rust("tool_config.rs"), tsPath: ts("stores", "lappiStore.ts"), structs: ["LappiSettings"] },
  { label: "lappi-store", rustPath: rust("..", "vendored", "dc-lappi", "src", "record.rs"), tsPath: ts("stores", "lappiStore.ts"), structs: ["StoreStatus"] },
  {
    label: "lappi-pr-triage",
    rustPath: rust("lappi", "pr_triage.rs"),
    tsPath: ts("stores", "lappiStore.ts"),
    structs: [
      "PrTriageDiffFile",
      "PrTriageDiffScope",
      "PrTriageCollisionItem",
      "PrTriageCollisionSummary",
      "PrTriageImpactItem",
      "PrTriageImpactSummary",
      "PrTriageAdvisor",
      "PrTriageReport",
    ],
  },
  // Host load (`sysload`). Health reads these to say how much memory agents
  // use and whether the sampler is alive; a renamed field would read as
  // undefined, and an undefined footprint or tick count renders as nothing at
  // all — the "could not look" that must never pass for "nothing there".
  { label: "host-load-sampler", rustPath: rust("sysload", "sampler.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["HostLoadStatus", "HostLoadPulse"] },
  { label: "host-load-sensor", rustPath: rust("sysload.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["SensorReport", "Clock"] },
  { label: "host-load-snapshot", rustPath: rust("sysload", "snapshot.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["Snapshot", "WriterIdentity", "TickStats", "PublishedVerdict"] },
  { label: "host-load-readings", rustPath: rust("sysload", "sensor.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["HostSample", "Compressor", "CompressorDelta", "Cores", "CompressorSegments", "CpuUsage", "GpuSample", "MemorySample"] },
  { label: "host-load-processes", rustPath: rust("sysload", "procscan.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["ProcView", "AgentSession", "LaunchedTree", "ForeignProcess", "Orphan", "MemguardHealth", "SessionCount"] },
  { label: "host-load-trace", rustPath: rust("sysload", "trace.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["TraceRecord", "TracePeaks", "PreviousBoot"] },
  { label: "host-load-thresholds", rustPath: rust("sysload", "thresholds.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["Rule", "ModeRule", "Thresholds", "DiskFill", "DiskGuard", "HorizonRule", "HeadroomRule"] },
  { label: "host-load-settings",rustPath: rust("tool_config.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["HostLoadSettings", "HostLoadLeases", "HostLoadIdle"] },
  { label: "host-load-governor", rustPath: rust("sysload", "governor.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["GovernorVerdict", "GovernorReport", "GovernorPulse", "Shed"] },
  // The resource profile the status carries, and the budgets the terminal's
  // GPU pool and the graph cache are sized from (`resourceBudgets.ts`).
  { label: "host-load-profile", rustPath: rust("sysload", "profile.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["ResourceProfile"] },
  { label: "host-load-profile-budgets", rustPath: rust("sysload", "profile.rs"), tsPath: ts("resourceBudgets.ts"), structs: ["ResourceBudgets"] },
  // Build leases and idle sessions: `cmd_host_load_leases` and
  // `cmd_host_load_idle`. A renamed field would blank the Build slots block or
  // read an unknown count as zero, and nothing would fail.
  { label: "host-load-leases", rustPath: rust("sysload", "lease.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["LeaseRecord", "LeaseHolder", "LeaseWaiter", "LeaseCapacity", "LeaseStatus"] },
  { label: "host-load-idle", rustPath: rust("sysload", "activity.rs"), tsPath: ts("stores", "hostLoadStore.ts"), structs: ["IdleSession", "IdleReport"] },
  // What an agent CLI starts with in a terminal tab, and which modes this
  // build can expand. `modes` and `launchers` are what the chooser renders, so
  // a renamed field would empty the chooser rather than fail — leaving a panel
  // that offers nothing while reporting nothing wrong.
  { label: "agent-defaults", rustPath: rust("commands", "app.rs"), tsPath: ts("stores", "agentDefaultsStore.ts"), structs: ["AgentDefaultsView"] },
  { label: "compiler-cache", rustPath: rust("build_cache.rs"), tsPath: ts("buildCache", "client.ts"), structs: ["CompilerCacheStatus"] },
  { label: "agent-models", rustPath: rust("workbench", "agent_models.rs"), tsPath: ts("terminal", "agentModelCatalog.ts"), structs: ["AgentModelOption", "AgentModelCatalog"] },
  // Per-repository DevCouncil setup, and the inventory behind it. These land
  // on every repository the user opens, so a rename that made `exclude` or
  // `workspace_registry` read as undefined would silently turn "we hid the
  // index from git status" into a claim nothing backs.
  { label: "devcouncil-init", rustPath: rust("devmap", "init.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["InitReport"] },
  { label: "devcouncil-components", rustPath: rust("tool_install", "components.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["ComponentStatus", "PresetStatus", "SuiteStatus", "SuiteReport"] },
  { label: "runtime-catalog", rustPath: rust("tool_install", "runtime_catalog.rs"), tsPath: ts("tools", "onboardingPreflight.ts"), structs: ["RuntimeDepPlan", "RuntimeDepStatus", "RuntimeDepsPreflightReport", "RuntimeDepInstallOutcome"] },
  { label: "devmap-doctor", rustPath: rust("devmap", "cli.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["DoctorReport"] },
  { label: "devmap-integrate", rustPath: rust("devmap", "integrate.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["IntegrationEntry", "IntegrationPlan"] },
  // The live gate's own facts. Unguarded until a `daemon_pending` field was
  // added to it: every field here is a reason the index did or did not
  // rebuild, so a mirror that drops one turns the strip's explanation into a
  // guess. The TS interface is named for the DTO, not the internal gate input
  // of the same stem, because the DTO is what crosses the wire.
  { label: "devmap-live-facts", rustPath: rust("devmap", "live.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["LiveRefreshFactsDto"] },
  // The repository-surface payloads. Each has a hand-written TypeScript mirror
  // the UI branches on, so they are checked rather than excused: a renamed
  // Rust field would otherwise surface as a silently `undefined` property in
  // the operation banner, the stash list, or the remotes panel.
  { label: "repo-operation", rustPath: rust("engine", "repo_op.rs"), tsPath: ts("repos", "operation.ts"), structs: ["RepoOperation"] },
  { label: "rebase-outcome", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("rebase", "planner.ts"), structs: ["RebaseOutcome"] },
  { label: "stash-options", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("repos", "stash.ts"), structs: ["StashSaveOptions"] },
  { label: "file-delete", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("files", "types.ts"), structs: ["DeleteOutcome"] },
  { label: "checkout-outcome", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("repos", "storeTypes.ts"), structs: ["CheckoutOutcome"] },
  { label: "discard", rustPath: rust("engine", "discard.rs"), tsPath: ts("files", "discardPreview.ts"), structs: ["DiscardFile", "LeftFile", "DiscardPlan", "Discarded"] },
  { label: "restore-loss", rustPath: rust("engine", "restore_loss.rs"), tsPath: ts("repos", "storeTypes.ts"), structs: ["RestoreLoss"] },
  { label: "rebase-range", rustPath: rust("engine", "git_writer.rs"), tsPath: ts("rebase", "planner.ts"), structs: ["RebaseRangeCommit"] },
  { label: "content-search", rustPath: rust("engine", "content_search.rs"), tsPath: ts("search", "types.ts"), structs: ["ContentMatch", "ContentSearchReport", "ContentSearchOptions"] },
  { label: "palette-files", rustPath: rust("palette", "index.rs"), tsPath: ts("palette", "files.ts"), structs: ["PaletteContext", "PaletteFileHit", "PaletteFileReport"] },
  { label: "stash-clear", rustPath: rust("engine", "stash_clear.rs"), tsPath: ts("repos", "stashBackup.ts"), structs: ["StashBackup", "StashBackups", "StashesCleared", "StashesBroughtBack"] },
  { label: "stash", rustPath: rust("engine", "stash.rs"), tsPath: ts("repos", "stash.ts"), structs: ["StashEntry", "StashList"] },
  { label: "remotes", rustPath: rust("engine", "remotes.rs"), tsPath: ts("repos", "remotes.ts"), structs: ["PushDestination", "RemoteInfo", "RemoteList", "PruneTagsPreview"] },
  { label: "submodules", rustPath: rust("engine", "submodules.rs"), tsPath: ts("repos", "submodules.ts"), structs: ["SubmoduleInfo", "SubmoduleList"] },
  // Events are a second wire surface: emitted payloads, not command returns.
  { label: "repo-events", rustPath: rust("watcher", "mod.rs"), tsPath: ts("repos", "events.ts"), structs: ["RepoChangedPayload", "RepoChange"] },
  { label: "coverage-artifact-events", rustPath: rust("watcher", "coverage_watch.rs"), tsPath: ts("repos", "events.ts"), structs: ["CoverageArtifactsChangedPayload"] },
  { label: "native-menu-state", rustPath: rust("desktop", "state.rs"), tsPath: ts("desktop", "menuState.ts"), structs: ["MenuState", "MenuLabel", "MenuRepository", "StatusCard", "MenuAgentRequest"] },
  { label: "awake", rustPath: rust("desktop", "awake", "model.rs"), tsPath: ts("awake", "types.ts"), structs: ["AwakeConfig", "WaitingAudioDevice", "RunningAppInfo", "ThrottledBrowserInfo", "SudoersSetupInfo", "AwakeSummary", "AwakeSnapshot"] },
  { label: "accessibility-display", rustPath: rust("desktop", "accessibility.rs"), tsPath: ts("ui", "transparencyPreference.ts"), structs: ["AccessibilityDisplay"] },
  { label: "native-events", rustPath: rust("desktop", "mod.rs"), tsPath: ts("desktop", "nativeActions.ts"), structs: ["NativeEvent"] },
  { label: "codeintel", rustPath: rust("codeintel", "mod.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["CodeintelSymbolHit", "CodeintelEdge", "CodeintelDeadSymbol", "CodeintelResponse", "CodeintelCoverageGaps", "CodeintelStatus"] },
  // Regression suspects. A named row rather than an entry on the unchecked
  // list: every field here is one the UI reads to tell a refusal apart from a
  // finding — `scope` going missing, `body_changed` narrowing from three
  // states to a bool, or `refusals` being renamed would each turn "could not
  // examine" into "found nothing" with nothing to catch it.
  { label: "codeintel-suspects", rustPath: rust("codeintel", "suspects.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["CodeintelTouchedSymbol", "CodeintelSuspect", "CodeintelSuspectScope", "CodeintelSuspectsPayload"] },
  // The query envelope's freshness object lives in the vendored query model
  // and is serialized as-is. Listing it here is what stops a field rename
  // from looking like a verified bool on the TypeScript side.
  { label: "codeintel-freshness", rustPath: path.join(REPO_ROOT, "src-tauri", "vendored", "devmap-query", "src", "model.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["SourceFreshness", "UnresolvedNamesakes", "UnresolvedSite"] },
  { label: "codeintel-exclusions", rustPath: path.join(REPO_ROOT, "src-tauri", "vendored", "devmap-analyze", "src", "model.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["DeadEvidence", "ExcludedPopulation", "ExcludedLanguage"] },
  { label: "codeintel-dead-clusters", rustPath: path.join(REPO_ROOT, "src-tauri", "vendored", "devmap-analyze", "src", "dead_clusters.rs"), tsPath: ts("codeintel", "types.ts"), structs: ["DeadClusterReport"] },
  { label: "provenance", rustPath: rust("engine", "provenance.rs"), tsPath: ts("provenance", "types.ts"), structs: ["VerificationNote", "SessionEpisodeNote", "ProvenanceFreshness"] },
  // The durable log's self-report. `degraded` is the field that must not
  // drift: drop it and an incomplete log renders as a complete one.
  { label: "diagnostics", rustPath: rust("logging.rs"), tsPath: ts("diagnostics", "types.ts"), structs: ["PersistedLog"] },
  // The log directory's account of itself. `capped_short` and `degraded` are the
  // fields that must not drift: drop either and a record cut short by the size
  // cap, or a prune that could not run, reads as a full seven days.
  { label: "log-files", rustPath: rust("logging", "retention.rs"), tsPath: ts("diagnostics", "logFiles.ts"), structs: ["LogFileInfo", "LogPruneSummary", "LogFilesReport"] },
  // A crash marker is shown, edited and posted from what these fields say: a
  // dropped field would silently send a report without its message or build.
  { label: "crash-report", rustPath: rust("logging", "crash.rs"), tsPath: ts("diagnostics", "crashReport.ts"), structs: ["CrashMarker", "CrashReportView", "Preflight", "DuplicateCheck", "PostOutcome", "CrashBundle", "SafeModeStatus"] },
  { label: "crash-issue-hit", rustPath: rust("github", "upstream.rs"), tsPath: ts("diagnostics", "crashReport.ts"), structs: ["IssueHit"] },
  { label: "log-forward", rustPath: rust("logging", "forward.rs"), tsPath: ts("diagnostics", "logFiles.ts"), structs: ["ForwardOutcome"] },
  // A degraded subsystem and a mismatched daemon are only ever shown, so a
  // dropped field would silently stop saying so.
  { label: "degraded-subsystems", rustPath: rust("supervisor.rs"), tsPath: ts("diagnostics", "types.ts"), structs: ["Degraded"] },
  { label: "daemon-status", rustPath: rust("daemon_lock.rs"), tsPath: ts("diagnostics", "types.ts"), structs: ["DaemonStatus"] },
  // Agent Inbox & Coordination Bus IPC contracts.
  { label: "agent-bus", rustPath: rust("engine", "agent_bus.rs"), tsPath: ts("agents", "inboxTypes.ts"), structs: ["AgentLaneClaim", "AgentBusMessage", "AgentInboxThread", "PeerCapabilities", "ReconciledPeer", "AgentWorkHandoff", "ClaimTransferResult"] },
  { label: "agent-bus-remote", rustPath: rust("engine", "agent_bus", "remote.rs"), tsPath: ts("agents", "inboxTypes.ts"), structs: ["RemoteOrigin"] },
  { label: "agent-change-brief", rustPath: rust("insights", "change_brief.rs"), tsPath: ts("agents", "inboxTypes.ts"), structs: ["ChangeBrief", "BriefFile", "BriefSymbol", "BriefImpact", "BriefFreshness", "BriefCollision", "BriefCollisions"] },
  { label: "launch-preflight", rustPath: rust("engine", "agent_bus.rs"), tsPath: ts("insights", "preflightTypes.ts"), structs: ["RadarScanError", "PreflightClaimHit", "PreflightDirtyHit", "PreflightSemanticHit", "PreflightOdbHit", "PreflightBranchDivergence", "LaunchPreflightVerdict"] },
  { label: "agent-inbox-ipc", rustPath: rust("commands", "worktrees.rs"), tsPath: ts("agents", "inboxTypes.ts"), structs: ["InboxSnapshot", "InboxMessageReceipt", "AgentPeersSnapshot", "AgentHandoffReceipt"] },
  { label: "agent-peer-listing", rustPath: rust("mcp", "a2a.rs"), tsPath: ts("agents", "inboxTypes.ts"), structs: ["HiddenPeerCounts"] },
  { label: "agent-inbox-decompose", rustPath: rust("workbench.rs"), tsPath: ts("agents", "inboxTypes.ts"), structs: ["InboxDecomposeSubtask", "InboxDecomposeReceipt"] },
  { label: "browser", rustPath: rust("browser", "mod.rs"), tsPath: ts("browser", "browserSession.ts"), structs: ["BrowserSnapshotPreview", "BrowserElementRect", "BrowserElementPick"] },
  // The browser pane's empty state offers these servers and the run script's preview
  // URL; a renamed field would read as "nothing is listening".
  { label: "browser-local-servers", rustPath: rust("browser", "local_servers.rs"), tsPath: ts("browser", "browserSession.ts"), structs: ["LocalServerDiscovery", "LocalServerInfo", "RunScriptInfo"] },
  // What Browser sessions may open: a renamed field would show the limit as off.
  { label: "browser-settings", rustPath: rust("tool_config.rs"), tsPath: ts("browser", "browserSession.ts"), structs: ["BrowserSettings"] },
  { label: "terminal-agent-events", rustPath: TERMINAL_RUST_SOURCE, tsPath: ts("terminal", "agentEvents.ts"), structs: ["TerminalAgentMetaPayload", "TerminalAgentTouchedFilePayload"] },
  { label: "terminal-orchestrate-events", rustPath: rust("terminal", "orchestrate.rs"), tsPath: ts("terminal", "agentEvents.ts"), structs: ["TerminalChildSpawnedPayload", "TerminalChildClosedPayload", "TerminalOpenFileRequestPayload"] },
  { label: "manvi-steward-settings", rustPath: rust("tool_config.rs"), tsPath: ts("steward", "types.ts"), structs: ["RepoStewardOverride", "EffectiveStewardPolicy", "ManviStewardSettings"] },
  { label: "manvi-steward", rustPath: rust("harness", "steward.rs"), tsPath: ts("steward", "types.ts"), structs: ["StewardCleanItem", "StewardTickRecord", "ManviStewardStatus"] },
  // Idle memory: the Settings row reads the mode and the hibernation status,
  // and `cmd_main_ready` hands a rebuilt page the snapshot it was hibernated
  // with. A dropped `snapshot` field would wake to a blank surface.
  { label: "idle-memory-settings", rustPath: rust("tool_config.rs"), tsPath: ts("runtime", "idleShedderWiring.ts"), structs: ["IdleMemorySettings"] },
  { label: "idle-memory", rustPath: rust("desktop", "hibernate.rs"), tsPath: ts("runtime", "idleShedderWiring.ts"), structs: ["IdleMemoryStatus", "WakePayload", "HibernationSnapshot"] },
  { label: "idle-trim", rustPath: rust("idle_trim.rs"), tsPath: ts("runtime", "idleShedderWiring.ts"), structs: ["IdleTrimReport"] },
  // Turn checkpoints (`refs/gitpulse/turns/`): `omissions` is how a partial
  // checkpoint says so, and a renamed field there would read as complete.
  { label: "turn-checkpoints", rustPath: rust("engine", "turn_checkpoint.rs"), tsPath: ts("diff", "turnCheckpoints.ts"), structs: ["TurnCheckpointList", "TurnCheckpointSummary", "Omissions", "TurnCheckpointDiff", "TurnCheckpointRestore"] },
  { label: "worktree-merge-batch", rustPath: rust("commands", "worktrees.rs"), tsPath: ts("workbench", "attemptWorktree.ts"), structs: ["WorktreeMergeBatchLane", "WorktreeMergeBatchOutcome", "WorktreeMergeBatchResult"] },
  { label: "post-land-restack", rustPath: rust("engine", "post_land_restack.rs"), tsPath: ts("workbench", "postLandRestack.ts"), structs: ["PostLandRestackStep", "RestackRecord"] },
  { label: "stack-restack", rustPath: rust("engine", "stack_restack.rs"), tsPath: ts("workbench", "postLandRestack.ts"), structs: ["PlannedMove", "AgreedRestack", "StackRestackPlan", "MovedBranch", "LeftOutBranch", "StackRestack"] },
  { label: "land-queue-train", rustPath: rust("engine", "land_queue.rs"), tsPath: ts("workbench", "attemptWorktree.ts"), structs: ["LandQueueTrainSlot", "LandQueueTrainEvent", "LandQueueStatusSnapshot"] },
  { label: "conflict-proposal-session", rustPath: rust("diff", "conflict_session.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["ProposalSessionFile", "ProposalSessionSnapshot", "ResolvedProposalTree"] },
  { label: "conflict-proposal-request", rustPath: rust("commands", "conflict.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["ProposalFileResolutionInput", "BuildProposalTreeInput"] },
  { label: "conflict-file-key", rustPath: rust("engine", "land_proposals.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["ConflictFileKey"] },
  { label: "non-standard-ref-inventory", rustPath: rust("ops.rs"), tsPath: ts("ops", "model.ts"), structs: ["NonStandardRefSample", "NonStandardRefNamespaceSummary", "NonStandardRefInventory"] },
  { label: "system-permissions", rustPath: rust("desktop", "permissions.rs"), tsPath: ts("desktop", "permissions.ts"), structs: ["AppBundleTrustInfo", "SystemPermissionEntry", "NeverRequestedPermission", "SystemPermissionsSnapshot"] },
  { label: "trusted-repositories", rustPath: rust("repository_trust.rs"), tsPath: ts("desktop", "permissions.ts"), structs: ["TrustedRepositoryEntry"] },
  { label: "isolation-commands", rustPath: rust("isolation", "effective.rs"), tsPath: ts("isolation", "types.ts"), structs: ["EnforcedIsolationPolicy"] },
  { label: "isolation-policy", rustPath: rust("isolation", "policy.rs"), tsPath: ts("isolation", "types.ts"), structs: ["CredentialBinding", "EgressPolicy", "ResourceLimits", "IsolationPolicy", "EnterprisePostureFloor", "FloorViolation"] },
  { label: "isolation-backend", rustPath: rust("isolation", "backend.rs"), tsPath: ts("isolation", "types.ts"), structs: ["BackendProbe"] },
  { label: "isolation-signing", rustPath: rust("isolation", "signing_profile.rs"), tsPath: ts("isolation", "types.ts"), structs: ["GitSigningSettings"] },
  { label: "isolation-devcontainer", rustPath: rust("isolation", "devcontainer.rs"), tsPath: ts("isolation", "types.ts"), structs: ["DevcontainerFinding", "DevcontainerAudit"] },
  { label: "isolation-reconcile", rustPath: rust("isolation", "reconcile.rs"), tsPath: ts("isolation", "types.ts"), structs: ["ReconcileReport"] },
  { label: "isolation-egress", rustPath: rust("isolation", "egress_proxy.rs"), tsPath: ts("isolation", "types.ts"), structs: ["EgressAuditEntry"] },
  { label: "isolation-signing-log", rustPath: rust("isolation", "git_signing_broker.rs"), tsPath: ts("isolation", "types.ts"), structs: ["SigningAuditEntry"] },
  { label: "enterprise-policy", rustPath: rust("enterprise_status.rs"), tsPath: ts("enterprise", "types.ts"), structs: ["EnterprisePolicyStatus", "EnterpriseFloorStatus"] },
  { label: "enterprise-locks", rustPath: rust("enterprise_policy", "locks.rs"), tsPath: ts("enterprise", "types.ts"), structs: ["LockedSetting"] },
  // Remote runners (spec 004): the Runners panel reads probe results, approvals,
  // sessions and budgets from these, and a renamed field would read as a runner
  // that is not ready, an approval that is gone, or a budget of nothing.
  // ApprovalView is not here; see UNCHECKED in scripts/ipc-type-coverage-contract.test.ts.
  { label: "runners", rustPath: rust("runner", "types.rs"), tsPath: ts("runners", "client.ts"), structs: ["ApprovalList", "ProvisionBudgetView", "RunnerProbe", "RunnerSession", "RunnerStatus", "RunnerView", "StopOutcome", "TeardownOutcome"] },
  { label: "runner-cloud-vms", rustPath: rust("runner", "provision.rs"), tsPath: ts("runners", "client.ts"), structs: ["CloudVmsConfigView"] },
  { label: "runner-bring-back", rustPath: rust("runner", "bundle.rs"), tsPath: ts("runners", "client.ts"), structs: ["SnapshotReview", "RunnerSecretFinding", "RunnerQuarantineEntry", "RunnerQuarantineAccepted"] },
  // Campaign DAGs and best-of-N races: the matrix panel renders node and
  // candidate state from these.
  // The channel updater's status, staged payload and swap results. An install
  // kind or a refusal reason read under a stale name would show "unknown"
  // instead of why an update cannot be applied.
  { label: "updater", rustPath: rust("desktop", "updater.rs"), tsPath: ts("updates", "updaterClient.ts"), structs: ["UpdaterChannelStatus", "StagedUpdate", "UpdateReadiness", "WindowsInstallerMetadata", "ApplySwapOutcome", "RollbackOutcome"] },
  { label: "auto-resolve", rustPath: rust("engine", "conflict_service.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["AutoResolveFilePreview", "AutoResolveAllOutcome"] },
  { label: "auto-resolved-file", rustPath: rust("engine", "conflict_service.rs"), tsPath: ts("branches", "types.ts"), structs: ["AutoResolvedFile"] },
  { label: "proposal-list", rustPath: rust("engine", "land_proposals.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["ProposalListReport"] },
  { label: "proposal-land", rustPath: rust("engine", "land_queue.rs"), tsPath: ts("diff", "conflictSession.ts"), structs: ["ResolvedProposalLandOutcome"] },
  { label: "best-of-n-promote", rustPath: rust("engine", "best_of_n.rs"), tsPath: ts("campaigns", "client.ts"), structs: ["BestOfNPromoteResponse"] },
  { label: "checkpoint-settings", rustPath: rust("commands", "app.rs"), tsPath: ts("diff", "turnCheckpoints.ts"), structs: ["TurnCheckpointSettingsView", "ClaimGuardSettingsView"] },
  { label: "repo-config", rustPath: rust("engine", "git_reader.rs"), tsPath: ts("repos", "repoConfig.ts"), structs: ["ConfigEntry"] },
  { label: "host-resign-push", rustPath: rust("isolation", "git_boundary.rs"), tsPath: ts("isolation", "types.ts"), structs: ["HostResignPushResult"] },
  { label: "keybindings-validation", rustPath: rust("keybindings", "mod.rs"), tsPath: ts("keyboard", "keybindingsBridge.ts"), structs: ["KeybindingsValidationResult"] },
  { label: "keybindings-snapshot", rustPath: rust("keybindings", "mod.rs"), tsPath: ts("stores", "keymapStore.ts"), structs: ["UserConfigSnapshot"] },
  { label: "pr-triage-batch", rustPath: rust("lappi", "pr_triage.rs"), tsPath: ts("stores", "lappiStore.ts"), structs: ["PrTriageBatchReport"] },
  { label: "planned-symbols", rustPath: rust("tasks", "mod.rs"), tsPath: ts("tasks", "scopes.ts"), structs: ["SetPlannedSymbolsResult"] },
  { label: "wave-batch-plan", rustPath: rust("engine", "agent_bus.rs"), tsPath: ts("insights", "preflightTypes.ts"), structs: ["WaveBatchPlanResult"] },
  { label: "work-snapshot", rustPath: rust("work_snapshot.rs"), tsPath: ts("work", "load.ts"), structs: ["WorkSnapshot"] },
  { label: "campaigns", rustPath: rust("campaigns", "commands.rs"), tsPath: ts("campaigns", "client.ts"), structs: ["CampaignDagView", "ReplayBundleExport"] },
  { label: "best-of-n", rustPath: rust("engine", "best_of_n.rs"), tsPath: ts("campaigns", "client.ts"), structs: ["BestOfNRaceView", "ComparisonMatrix", "ComparisonRow"] },
  // The policy dry-run and scoped capability grants: a renamed `status` or
  // `expires_at` would read as no verdict or a grant that never ends.
  { label: "policy-dry-run", rustPath: rust("harness", "policy.rs"), tsPath: ts("harness", "policySimulator.ts"), structs: ["PolicyDryRunResult"] },
  { label: "capability-grants", rustPath: rust("grants", "capability.rs"), tsPath: ts("harness", "policySimulator.ts"), structs: ["CapabilityGrant"] },
  { label: "custom-launchers", rustPath: rust("tool_config.rs"), tsPath: ts("settings", "platformOps.ts"), structs: ["CustomLauncherProfile"] },
  { label: "diagnostics-bundle", rustPath: rust("desktop", "diagnostics.rs"), tsPath: ts("settings", "platformOps.ts"), structs: ["DiagnosticsBundleReceipt"] },
  { label: "forge", rustPath: rust("github", "forge", "mod.rs"), tsPath: ts("forge", "client.ts"), structs: ["ForgeCapabilities", "ForgeNoteReceipt", "ForgeRepoRef"] },
  { label: "forge-credentials", rustPath: rust("github", "forge", "credentials.rs"), tsPath: ts("forge", "client.ts"), structs: ["IntegrationTokenStatus"] },
  { label: "tracker-import", rustPath: rust("github", "forge", "trackers.rs"), tsPath: ts("forge", "client.ts"), structs: ["WorkbenchImportedTask"] },
  { label: "transcript-fts", rustPath: rust("ledger", "transcript_fts.rs"), tsPath: ts("insights", "searchInspector.ts"), structs: ["TranscriptFtsHit", "TranscriptFtsSearchResponse"] },
  { label: "mcp-inspector", rustPath: rust("mcp", "inspector.rs"), tsPath: ts("insights", "searchInspector.ts"), structs: ["McpInspectorSnapshot"] },
  // The live spend HUD and its breakers: a renamed cap would read as no limit.
  { label: "spend", rustPath: rust("insights", "spend.rs"), tsPath: ts("insights", "spendHud.ts"), structs: ["SpendBreakerConfig", "SpendBreakerSettings", "SpendSummary"] },
  // Coalesced static boot snapshot (`cmd_boot_snapshot`).
  {
    label: "boot-snapshot",
    rustPath: rust("commands", "boot.rs"),
    tsPath: ts("boot", "bootSnapshot.ts"),
    structs: [
      "BootWindowStateSnapshot",
      "BootUserConfigSnapshot",
      "BootSafeModeSection",
      "BootPendingOpenSection",
      "BootToolConfigSection",
      "BootFeaturesSection",
      "BootWindowStateSection",
      "BootUserConfigSection",
      "BootSnapshot",
    ],
  },
  // Batched deferred background tab resolution (`cmd_resolve_repo_paths_batch`).
  {
    label: "repo-batch-resolve",
    rustPath: rust("commands", "repo.rs"),
    tsPath: ts("repos", "storeTypes.ts"),
    structs: ["BatchResolvedRepoItem"],
  },
]);

/**
 * Strip // and block comments so they cannot masquerade as code tokens.
 *
 * One pass, so whichever comment opens first wins: a `/*` written inside a
 * line comment (a doc line naming `hooks/*`) is text, not the start of a
 * block comment that would swallow the declarations after it.
 * @param {string} source
 */
function stripComments(source) {
  return source.replace(/\/\*[\s\S]*?\*\/|\/\/[^\n]*/g, "");
}

/** Line/column-free index helper for diagnostics.
 * @param {string} source
 * @param {number} index
 */
function lineOf(source, index) {
  return source.slice(0, index).split("\n").length;
}

/**
 * Return the body between the first balanced `{...}` at/after `from`, plus
 * the declaration text just before it (attributes included via caller).
 *
 * @param {string} source comment-stripped source
 * @param {number} openIndex index of the opening `{`
 */
function balancedBody(source, openIndex) {
  let depth = 0;
  for (let i = openIndex; i < source.length; i += 1) {
    const ch = source[i];
    if (ch === "{") depth += 1;
    if (ch === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(openIndex + 1, i);
    }
  }
  throw new Error("unbalanced braces");
}

/**
 * Attributes immediately preceding an item (back to the previous item end).
 * @param {string} stripped comment-stripped source
 * @param {number} declIndex index of `pub struct` / `pub enum` keyword start
 */
function precedingAttributes(stripped, declIndex) {
  // -1, not 0: the floor is "nothing precedes it", and slicing from 0 + 1
  // ate the leading `#` of an attribute on the first item in a file. That
  // dropped the attribute silently — including a rename_all this checker is
  // supposed to refuse loudly, which would have reported an unverifiable
  // struct as verified.
  const prevEnd = Math.max(
    stripped.lastIndexOf("}", declIndex),
    stripped.lastIndexOf(";", declIndex),
    -1,
  );
  return stripped.slice(prevEnd + 1, declIndex);
}

/**
 * Parse one `#[serde(...)]` attribute string into its options.
 * @param {string} attr e.g. `#[serde(rename_all = "snake_case")]`
 */
function serdeOptions(attr) {
  const inner = /#\[\s*serde\s*\(([\s\S]*)\)\s*\]/.exec(attr);
  if (!inner) return null;
  /** @type {Map<string, string>} */
  const options = new Map();
  for (const pair of inner[1].split(",")) {
    const eq = pair.indexOf("=");
    if (eq === -1) {
      options.set(pair.trim(), "");
    } else {
      options.set(pair.slice(0, eq).trim(), pair.slice(eq + 1).trim().replace(/^['"]|['"]$/g, ""));
    }
  }
  return options;
}

/**
 * Apply serde's `rename_all` to a snake_case field ident.
 *
 * Only the rules this repo actually uses are implemented; anything else is
 * still refused loudly by the caller rather than guessed at. This mirrors
 * serde's own algorithm (segments capitalized and joined, then the first
 * character lowered for camelCase) rather than approximating it with a regex,
 * so `a__b` maps the way serde maps it and not one character differently.
 *
 * @param {string} ident
 * @param {string | undefined} rule
 */
export function applyRenameAll(ident, rule) {
  if (rule === undefined || rule === "snake_case") return ident;
  if (rule === "camelCase") {
    const pascal = ident
      .split("_")
      .map((part) => (part === "" ? "" : part[0].toUpperCase() + part.slice(1)))
      .join("");
    return pascal === "" ? "" : pascal[0].toLowerCase() + pascal.slice(1);
  }
  throw new Error(`unsupported rename_all rule: ${rule}`);
}

/** rename_all rules this checker can resolve statically. */
export const SUPPORTED_RENAME_ALL = Object.freeze(["snake_case", "camelCase"]);

/**
 * Normalize the Rust types used by the checked payloads to their JSON wire
 * equivalents. This is deliberately small and explicit: an unfamiliar type
 * is kept as a named token so a refactor cannot silently become `unknown`.
 *
 * @param {string} type
 * @returns {string}
 */
function normalizeRustType(type) {
  // Drop reference lifetimes before collapsing whitespace, or `&'static str`
  // survives as the token `&'staticstr` and never matches `&str`.
  const compact = type.replace(/&\s*'\w+\s+/g, "&").replace(/\s+/g, "");
  const option = /^Option<(.*)>$/.exec(compact);
  if (option) return [normalizeRustType(option[1]), "null"].sort().join("|");
  const vector = /^Vec<(.*)>$/.exec(compact);
  if (vector) return `${normalizeRustType(vector[1])}[]`;
  const array = /^\[(.*);\d+\]$/.exec(compact);
  if (array) return `${normalizeRustType(array[1])}[]`;
  // serde writes a tuple as a JSON array, so `(String, String)` is read the way
  // `normalizeTsType` reads `[string, string]`: one element type is `string[]`,
  // and a mixed tuple stays a tuple.
  const tuple = /^\((.+)\)$/.exec(compact);
  if (tuple) {
    const elements = splitTopLevel(tuple[1], ",").map(normalizeRustType);
    if (elements.every((element) => element === elements[0])) return `${elements[0]}[]`;
    return `[${elements.join(",")}]`;
  }
  // A string-keyed map is a JSON object on the wire, whichever map type and
  // module path wrote it. Only `String` keys: serde writes other key types
  // as strings too, but TypeScript would then claim a key type it never gets.
  const map = /^(?:BTreeMap|HashMap|IndexMap)<String,(.*)>$/.exec(stripTypePath(compact));
  if (map) return `Record<string,${normalizeRustType(map[1])}>`;
  if (compact === "String" || compact === "&str" || compact === "str") return "string";
  // serde writes a path as a JSON string (and refuses one that is not UTF-8),
  // so `PathBuf` meets TypeScript's `string`.
  if (stripTypePath(compact) === "PathBuf") return "string";
  if (compact === "bool") return "boolean";
  if (/^(?:u|i)(?:8|16|32|64|128|size)$/.test(compact) || /^(?:f32|f64)$/.test(compact)) {
    return "number";
  }
  // A generic wire type (`Reading<u64>`) is its name with each argument read
  // the same way, so `Reading<u64>` and TypeScript's `Reading<number>` meet.
  // Without this no field of a generic type could ever agree with its twin.
  const generic = /^((?:[A-Za-z_]\w*::)*[A-Za-z_]\w*)<(.*)>$/.exec(compact);
  if (generic) {
    const args = splitTopLevel(generic[2], ",").map(normalizeRustType);
    return `${stripTypePath(generic[1])}<${args.join(",")}>`;
  }
  // `crate::graph::RefDecoration` and `RefDecoration` are one wire type; serde
  // never writes a struct's path, and TypeScript has no notion of one. Keeping
  // the qualifier made every cross-module field read as drift, which is why
  // this checker only ever covered types whose fields stayed in one module.
  return stripTypePath(compact);
}

/**
 * Drop leading `foo::bar::` module qualifiers from a named type.
 * @param {string} type
 */
function stripTypePath(type) {
  return type.replace(/^(?:[A-Za-z_]\w*::)+/, "");
}

/**
 * Split a type expression at top-level separators only.
 * @param {string} type
 * @param {string} separator
 * @returns {string[]}
 */
function splitTopLevel(type, separator) {
  const parts = [];
  let depth = 0;
  let current = "";
  for (const ch of type) {
    if ("<[{(".includes(ch)) depth += 1;
    if (">]})".includes(ch)) depth -= 1;
    if (ch === separator && depth === 0) {
      parts.push(current);
      current = "";
    } else {
      current += ch;
    }
  }
  parts.push(current);
  return parts;
}

/**
 * Normalize the TypeScript types used by the checked interfaces to the same
 * compact wire vocabulary as the Rust side.
 *
 * @param {string} type
 * @returns {string}
 */
function normalizeTsType(type) {
  const compact = type.replace(/\s+/g, "");
  const unionParts = splitTopLevel(compact, "|");
  if (unionParts.length > 1) {
    const unions = unionParts.map((part) => normalizeTsType(part));
    return [...new Set(unions)].sort().join("|");
  }
  // A string-literal type is a `string` on the wire. Treating it as its own
  // type made a union of literals drift against a Rust `String`, which is
  // backwards: `"available" | "unavailable"` is strictly more precise than
  // `string`, and refusing it would push every author toward the weaker one.
  // Only whole-literal forms collapse; nothing else about the union changes,
  // so `string | null` still differs from `string`.
  if (/^"[^"]*"$/.test(compact) || /^'[^']*'$/.test(compact)) return "string";
  const array = /^(.*)\[\]$/.exec(compact);
  if (array) return `${normalizeTsType(array[1])}[]`;
  const genericArray = /^Array<(.*)>$/.exec(compact);
  if (genericArray) return `${normalizeTsType(genericArray[1])}[]`;
  // `Record<string, V>` and `{ [key: string]: V }` are the same JSON object.
  const record = /^Record<string,(.*)>$/.exec(compact) ?? /^\{\[\w+:string\]:(.*?);?\}$/.exec(compact);
  if (record) return `Record<string,${normalizeTsType(record[1])}>`;
  // A tuple of one element type is the JSON array a Rust `[T; N]` writes:
  // `[number, number, number]` is `[f64; 3]`. A mixed tuple stays a tuple.
  const tuple = /^\[(.+)\]$/.exec(compact);
  if (tuple) {
    const elements = splitTopLevel(tuple[1], ",").map(normalizeTsType);
    if (elements.every((element) => element === elements[0])) return `${elements[0]}[]`;
    return `[${elements.join(",")}]`;
  }
  // A generic wire type, argument by argument, as on the Rust side.
  const generic = /^([A-Za-z_]\w*)<(.*)>$/.exec(compact);
  if (generic) {
    const args = splitTopLevel(generic[2], ",").map(normalizeTsType);
    return `${generic[1]}<${args.join(",")}>`;
  }
  if (compact === "string" || compact === "boolean" || compact === "number" || compact === "null" || compact === "undefined") {
    return compact;
  }
  return compact;
}

/**
 * Extract field entries from a Rust struct body: top-level comma segments,
 * each optionally led by attributes, shaped `pub name: Type`.
 *
 * @param {string} body comment-stripped struct body
 * @param {string | undefined} [renameAll] struct-level serde rename_all rule
 * @returns {{ fields: Map<string, { type: string, optional: boolean }>, unparseable: string[], flattened: string[] }}
 *          wire-name -> normalized wire type/presence; unparseable segments verbatim;
 *          the type names of `#[serde(flatten)]` fields
 */
function parseRustFields(body, renameAll) {
  /** @type {string[]} */
  const segments = [];
  let depth = 0;
  let current = "";
  for (const ch of body) {
    if (ch === "<" || ch === "(" || ch === "[") depth += 1;
    if (ch === ">" || ch === ")" || ch === "]") depth -= 1;
    if (ch === "," && depth === 0) {
      segments.push(current);
      current = "";
    } else {
      current += ch;
    }
  }
  if (current.trim() !== "") segments.push(current);

  /** @type {Map<string, { type: string, optional: boolean }>} */
  const fields = new Map();
  const unparseable = [];
  /** @type {string[]} */
  const flattened = [];
  for (const rawSegment of segments) {
    const segment = rawSegment.trim();
    if (segment === "") continue;
    /** @type {string[]} */
    const attrs = [];
    let rest = segment;
    for (;;) {
      const attr = /^#\[[^\]]*\]\s*/.exec(rest);
      if (!attr) break;
      attrs.push(attr[0]);
      rest = rest.slice(attr[0].length);
    }
    const fieldDecl = /^(?:pub(?:\([^)]*\))?\s+)?(?:r#)?([A-Za-z_]\w*)\s*:/.exec(rest.trim());
    if (!fieldDecl) {
      unparseable.push(segment.replace(/\s+/g, " ").slice(0, 80));
      continue;
    }
    // rename_all first; a per-field `rename` overrides it below, literally.
    let wireName = applyRenameAll(fieldDecl[1], renameAll);
    let skipped = false;
    let optional = false;
    /** @type {string | undefined} */
    let skipIf;
    for (const attr of attrs) {
      const options = serdeOptions(attr);
      if (!options) continue;
      if (options.has("skip")) skipped = true;
      // A flattened field is not a key on the wire: its struct's fields are
      // written beside this struct's own. They are merged in by `runTypeCheck`
      // from the contract's `flattenFrom` source.
      if (options.has("flatten")) {
        skipped = true;
        flattened.push(rest.trim().slice(rest.trim().indexOf(":") + 1).trim());
      }
      if (options.has("skip_serializing_if")) skipIf = options.get("skip_serializing_if");
      // `skip_serializing_if` alone decides wire presence. `#[serde(default)]`
      // is a *deserialization* attribute — it supplies a value when a field is
      // missing from input, and never stops serde from writing the field out.
      // Treating it as wire-optional demanded that TypeScript mark fields
      // optional that Rust always sends, which is drift the checker invented.
      if (options.has("skip_serializing_if")) optional = true;
      if (options.has("rename") && typeof options.get("rename") === "string") {
        wireName = /** @type {string} */ (options.get("rename"));
      }
    }
    if (!skipped) {
      const type = rest.trim().slice(rest.trim().indexOf(":") + 1).trim();
      // `Option<T>` is normally nullable on the wire, but paired with
      // `skip_serializing_if = "Option::is_none"` the key is omitted instead —
      // absent-or-T, never null. That is exactly TypeScript's `p?: T`, so
      // normalizing it to `null|T` would report the idiomatic serde spelling
      // of an optional field as drift.
      const omitsNone = skipIf === "Option::is_none";
      const inner = /^Option<([\s\S]*)>$/.exec(type.replace(/\s+/g, ""));
      fields.set(wireName, {
        type: normalizeRustType(omitsNone && inner ? inner[1] : type),
        optional,
      });
    }
  }
  return { fields, unparseable, flattened };
}

/**
 * Locate each checked struct's declaration and body in the Rust source.
 *
 * @param {string} rustSource raw coverage.rs contents
 * @param {readonly string[]} [checked] struct names to parse
 * @param {{ requirePub?: boolean }} [options] `requirePub: false` reads structs
 *        that never cross IPC on their own, such as the `gh` JSON DTOs
 * @returns {{
 *   structs: Map<string, { fields: Map<string, { type: string, optional: boolean }>, line: number, flattened: string[] }>,
 *   unparseable: Array<{ struct: string, segment: string }>,
 *   violations: string[],
 * }}
 */
export function parseRustStructs(rustSource, checked = CHECKED_STRUCTS, { requirePub = true } = {}) {
  const stripped = stripComments(rustSource);
  const structs = new Map();
  /** @type {Array<{ struct: string, segment: string }>} */
  const unparseable = [];
  /** @type {string[]} */
  const violations = [];

  for (const name of checked) {
    // IPC payloads must be `pub` to be returned by a command, so a private one
    // is a real finding. Callers reading structs that never cross IPC on their
    // own — the `gh` JSON DTOs, say — opt out of that requirement.
    const declRe = new RegExp(`${requirePub ? "pub " : "(?:pub )?"}struct ${name}\\b`);
    const decl = declRe.exec(stripped);
    if (!decl) {
      violations.push(`rust: struct ${name} not found (renamed, removed${requirePub ? ", or made private" : ""}?)`);
      continue;
    }
    const openBrace = stripped.indexOf("{", decl.index);
    if (openBrace === -1) {
      violations.push(`rust: struct ${name} has no brace body`);
      continue;
    }

    // Struct-level serde renames change every wire name; only identity-safe
    // snake_case passes. Anything else must be resolved by hand, loudly.
    const attrs = precedingAttributes(stripped, decl.index);
    /** @type {string | undefined} */
    let renameAll;
    const serdeAttr = /#\[\s*serde\s*\([\s\S]*?\)\s*\]/.exec(attrs);
    if (serdeAttr) {
      const options = serdeOptions(serdeAttr[0]);
      const rule = options?.get("rename_all");
      if (rule !== undefined && !SUPPORTED_RENAME_ALL.includes(rule)) {
        violations.push(
          `rust: struct ${name} carries #[serde(rename_all = "${rule}")] — only ${SUPPORTED_RENAME_ALL.join(", ")} can be resolved statically; resolve manually`,
        );
        continue;
      }
      renameAll = rule;
    }

    try {
      const parsed = parseRustFields(balancedBody(stripped, openBrace), renameAll);
      for (const segment of parsed.unparseable) {
        unparseable.push({ struct: name, segment });
      }
      structs.set(name, { fields: parsed.fields, line: lineOf(rustSource, decl.index), flattened: parsed.flattened });
    } catch (err) {
      violations.push(`rust: could not parse struct ${name}: ${/** @type {Error} */ (err).message}`);
    }
  }
  return { structs, unparseable, violations };
}

/**
 * Parse one interface body into wire-name -> type/presence.
 *
 * @param {string} body comment-stripped interface body
 * @param {string} name interface name, for diagnostics
 * @param {Array<{ interface: string, segment: string }>} unparseable sink
 */
function parseInterfaceBody(body, name, unparseable) {
  /** @type {Map<string, { type: string, optional: boolean }>} */
  const props = new Map();
  let depth = 0;
  let current = "";
  const flush = () => {
    const segment = current.trim();
    current = "";
    if (segment === "") return;
    const prop = /^(?:readonly\s+)?(\w+)\s*(\?)?:\s*([\s\S]+)$/.exec(segment);
    if (!prop) {
      unparseable.push({ interface: name, segment: segment.replace(/\s+/g, " ").slice(0, 80) });
      return;
    }
    props.set(prop[1], { type: normalizeTsType(prop[3]), optional: prop[2] === "?" });
  };
  for (const ch of body) {
    if (ch === "{" || ch === "(" || ch === "[") depth += 1;
    if (ch === "}" || ch === ")" || ch === "]") depth -= 1;
    if ((ch === ";" || ch === "\n") && depth === 0) flush();
    else current += ch;
  }
  flush();
  return props;
}

/**
 * Parse one exported class body into wire-name -> type/presence.
 *
 * Supports class property declarations (`readonly code: string;`), including
 * multiline type annotations, and constructor parameter properties
 * (`constructor(readonly code: string)`), skipping method bodies and
 * private/protected members. Unparseable public property segments are recorded
 * in `unparseable` so incomplete class shapes never pass silently.
 *
 * @param {string} body comment-stripped class body
 * @param {string} name class name, for diagnostics
 * @param {Array<{ interface: string, segment: string }>} unparseable sink
 * @returns {Map<string, { type: string, optional: boolean }>}
 */
function parseClassBody(body, name, unparseable) {
  /** @type {Map<string, { type: string, optional: boolean }>} */
  const props = new Map();
  let depth = 0;
  let current = "";
  const flush = () => {
    const segment = current.trim();
    current = "";
    if (segment === "") return;
    const ctor = /^constructor\s*\(([\s\S]*?)\)\s*\{/.exec(segment);
    if (ctor) {
      for (const rawParam of splitTopLevel(ctor[1], ",")) {
        const param = rawParam.trim();
        const match = /^(?:(?:public\s+)?readonly|public(?:\s+readonly)?)\s+(\w+)\s*(\?)?:\s*([^=]+?)(?:\s*=.*)?$/.exec(
          param,
        );
        if (match) {
          props.set(match[1], { type: normalizeTsType(match[3]), optional: match[2] === "?" });
        }
      }
      return;
    }
    if (/^(?:private|protected|static|get|set|async)\b/.test(segment)) return;
    // Skip methods (contain `{` or `(` before `:`).
    const colonIdx = segment.indexOf(":");
    const parenIdx = segment.indexOf("(");
    if (colonIdx === -1 || (parenIdx !== -1 && parenIdx < colonIdx)) return;
    const prop = /^(?:public\s+)?(?:readonly\s+)?(\w+)\s*(\?)?:\s*([^=;]+?)(?:\s*=[\s\S]*)?$/.exec(segment);
    if (!prop) {
      unparseable.push({ interface: name, segment: segment.replace(/\s+/g, " ").slice(0, 80) });
      return;
    }
    props.set(prop[1], { type: normalizeTsType(prop[3]), optional: prop[2] === "?" });
  };
  for (const ch of body) {
    if (ch === "{" || ch === "(" || ch === "[") depth += 1;
    if (ch === "}" || ch === ")" || ch === "]") depth -= 1;
    if (ch === ";" && depth === 0) {
      flush();
    } else if (ch === "\n" && depth === 0) {
      if (/[:|&=]$/.test(current.trim())) {
        current += " ";
      } else {
        flush();
      }
    } else {
      current += ch;
    }
  }
  flush();
  return props;
}

/**
 * Parse `export interface Name { ... }` (or `export class Name { ... }`) bodies from the TS source.
 *
 * @param {string} tsSource raw types.ts contents
 * @returns {{
 *   interfaces: Map<string, { props: Map<string, { type: string, optional: boolean }>, line: number }>,
 *   unparseable: Array<{ interface: string, segment: string }>,
 *   violations: string[],
 *   stringAliases: Set<string>,
 * }}
 */
export function parseTsInterfaces(tsSource, checked = CHECKED_STRUCTS) {
  const stripped = stripComments(tsSource);
  const interfaces = new Map();
  const stringAliases = stringLiteralAliases(stripped);
  /** @type {Array<{ interface: string, segment: string }>} */
  const unparseable = [];
  /** @type {string[]} */
  const violations = [];

  for (const name of checked) {
    const declRe = new RegExp(`export interface ${name}\\b`);
    const decl = declRe.exec(stripped);
    if (!decl) {
      const classDecl = new RegExp(`export class ${name}\\b`).exec(stripped);
      if (!classDecl) {
        violations.push(`ts: interface ${name} not found (renamed, removed, or not exported?)`);
        continue;
      }
      const classBrace = stripped.indexOf("{", classDecl.index);
      if (classBrace === -1) {
        violations.push(`ts: class ${name} has no brace body`);
        continue;
      }
      const heritage = stripped.slice(classDecl.index, classBrace);
      /** @type {Map<string, { type: string, optional: boolean }>} */
      const inherited = new Map();
      if (/\bextends\s+Error\b/.test(heritage)) {
        inherited.set("message", { type: "string", optional: false });
      }
      try {
        const body = balancedBody(stripped, classBrace);
        const props = new Map([...inherited, ...parseClassBody(body, name, unparseable)]);
        interfaces.set(name, { props, line: lineOf(tsSource, classDecl.index) });
      } catch (err) {
        violations.push(`ts: could not parse class ${name}: ${/** @type {Error} */ (err).message}`);
      }
      continue;
    }
    const openBrace = stripped.indexOf("{", decl.index);
    if (openBrace === -1) {
      violations.push(`ts: interface ${name} has no brace body`);
      continue;
    }
    // `interface A extends B` splits one wire shape across two declarations.
    // Inherited props are resolved from this same file; a base declared
    // elsewhere is reported rather than skipped, because skipping it would
    // surface later as a pile of "Rust sends a field TS lacks" violations
    // whose real cause is one unreadable base.
    const heritage = stripped.slice(decl.index, openBrace);
    const bases = /\bextends\b([^{]*)/.exec(heritage);
    /** @type {Map<string, { type: string, optional: boolean }>} */
    const inherited = new Map();
    if (bases) {
      for (const raw of bases[1].split(",")) {
        const base = raw.trim();
        if (base === "") continue;
        const baseDecl = new RegExp(`(?:export\\s+)?interface ${base}\\b`).exec(stripped);
        const baseBrace = baseDecl ? stripped.indexOf("{", baseDecl.index) : -1;
        if (!baseDecl || baseBrace === -1) {
          violations.push(
            `ts: interface ${name} extends ${base}, which is not declared in this file — the wire shape cannot be assembled`,
          );
          continue;
        }
        for (const [key, value] of parseInterfaceBody(
          balancedBody(stripped, baseBrace),
          base,
          unparseable,
        )) {
          inherited.set(key, value);
        }
      }
    }
    try {
      const body = balancedBody(stripped, openBrace);
      // Own props last: an interface narrowing an inherited one wins, exactly
      // as TypeScript resolves it.
      const props = new Map([
        ...inherited,
        ...parseInterfaceBody(body, name, unparseable),
      ]);
      interfaces.set(name, { props, line: lineOf(tsSource, decl.index) });
    } catch (err) {
      violations.push(`ts: could not parse interface ${name}: ${/** @type {Error} */ (err).message}`);
    }
  }
  return { interfaces, unparseable, violations, stringAliases };
}

/**
 * Names of the type aliases in one TS source whose every member is a string
 * literal (`type RaceStatus = "running" | "promoted"`). Such an alias is a
 * `string` on the wire exactly as the inline union is (see normalizeTsType);
 * naming it is what lets scripts/enum-variant-contract.test.ts compare it to
 * the Rust enum whose labels a view carries as a String.
 *
 * @param {string} stripped comment-stripped TS source
 * @returns {Set<string>}
 */
function stringLiteralAliases(stripped) {
  const aliases = new Set();
  for (const match of stripped.matchAll(/(?:^|\n)\s*(?:export\s+)?type\s+(\w+)\s*=\s*([^;]+);/g)) {
    const parts = splitTopLevel(match[2].replace(/\s+/g, ""), "|").filter((part) => part !== "");
    if (parts.length > 0 && parts.every((part) => /^"[^"]*"$/.test(part) || /^'[^']*'$/.test(part))) {
      aliases.add(match[1]);
    }
  }
  return aliases;
}

/**
 * Read a same-file string-literal alias as `string`, only where Rust sends a
 * string. A Rust enum field still compares by name, so an alias standing in
 * for an enum is not silently accepted against an unrelated String.
 *
 * @param {string} tsType normalized TS type
 * @param {string} rustType normalized Rust type
 * @param {Set<string> | undefined} aliases
 */
function widenStringAliases(tsType, rustType, aliases) {
  if (!aliases || aliases.size === 0) return tsType;
  if (!splitTopLevel(rustType, "|").includes("string")) return tsType;
  const parts = splitTopLevel(tsType, "|").map((part) => (aliases.has(part) ? "string" : part));
  return [...new Set(parts)].sort().join("|");
}

/**
 * Field-for-field diff of both sides.
 *
 * @param {ReturnType<typeof parseRustStructs>} rust
 * @param {ReturnType<typeof parseTsInterfaces>} ts
 */
export function compareTypes(rust, ts, checked = CHECKED_STRUCTS) {
  /** @type {Array<{ struct: string, rustOnly: string[], tsOnly: string[] }>} */
  const drifts = [];
  /** @type {Array<{ struct: string, field: string, rustType: string, tsType: string, rustOptional: boolean, tsOptional: boolean }>} */
  const typeDrifts = [];
  let fieldCount = 0;
  for (const name of checked) {
    const rustStruct = rust.structs.get(name);
    const tsIface = ts.interfaces.get(name);
    if (!rustStruct || !tsIface) continue;
    fieldCount += rustStruct.fields.size;
    const rustOnly = [...rustStruct.fields.keys()].filter((f) => !tsIface.props.has(f)).sort();
    const tsOnly = [...tsIface.props.keys()].filter((f) => !rustStruct.fields.has(f)).sort();
    if (rustOnly.length > 0 || tsOnly.length > 0) drifts.push({ struct: name, rustOnly, tsOnly });
    for (const field of rustStruct.fields.keys()) {
      const tsField = tsIface.props.get(field);
      if (!tsField) continue;
      const rustField = rustStruct.fields.get(field);
      if (!rustField) continue;
      // A TS optional property is a safe compatibility widening for a Rust
      // field that is always serialized (Option<T> is nullable, not absent).
      // The dangerous direction is Rust being able to omit a field while TS
      // requires it; that would surface as undefined at runtime.
      const tsType = widenStringAliases(tsField.type, rustField.type, ts.stringAliases);
      if (rustField.type !== tsType || (rustField.optional && !tsField.optional)) {
        typeDrifts.push({
          struct: name,
          field,
          rustType: rustField.type,
          tsType: tsField.type,
          rustOptional: rustField.optional,
          tsOptional: tsField.optional,
        });
      }
    }
  }
  return { drifts, typeDrifts, fieldCount };
}

/**
 * @param {{ rustPath: string, tsPath: string, structs?: readonly string[], flattenFrom?: string }} input
 *        `flattenFrom`: the Rust source declaring the structs that checked
 *        structs `#[serde(flatten)]` (default: `rustPath`)
 */
export function runTypeCheck({ rustPath, tsPath, structs = CHECKED_STRUCTS, flattenFrom }) {
  const rust = parseRustStructs(readFileSync(rustPath, "utf8"), structs);
  // `#[serde(flatten)]` writes the inner struct's fields into the outer object.
  for (const [outer, parsed] of rust.structs) {
    for (const inner of parsed.flattened) {
      // Unknown-key passthrough maps (`#[serde(flatten)] pub extra: serde_json::Map<String, serde_json::Value>`)
      // preserve future keys on disk without declaring fixed wire fields.
      if (/^(?:serde_json::)?Map<\s*String\s*,\s*(?:serde_json::)?Value\s*>$/.test(inner)) {
        continue;
      }
      const source = readFileSync(flattenFrom ?? rustPath, "utf8");
      const found = parseRustStructs(source, [inner]);
      const innerStruct = found.structs.get(inner);
      if (!innerStruct) {
        rust.violations.push(
          `rust: ${outer} flattens ${inner}, which is not a struct in ${flattenFrom ?? rustPath} (name it in the contract's flattenFrom)`,
        );
        continue;
      }
      for (const [name, field] of innerStruct.fields) parsed.fields.set(name, field);
    }
  }
  const ts = parseTsInterfaces(readFileSync(tsPath, "utf8"), structs);
  const { drifts, typeDrifts, fieldCount } = compareTypes(rust, ts, structs);

  /** @type {string[]} */
  const violations = [...rust.violations, ...ts.violations];
  for (const { struct, segment } of [...rust.unparseable.map((u) => ({ struct: u.struct, segment: u.segment }))]) {
    violations.push(`rust: unparseable entry in ${struct}: ${segment}`);
  }
  for (const { interface: iface, segment } of ts.unparseable) {
    violations.push(`ts: unparseable property in ${iface}: ${segment}`);
  }
  for (const drift of drifts) {
    for (const field of drift.rustOnly) {
      violations.push(`drift: ${drift.struct}.${field} exists in Rust but has no TS property (TS reads undefined)`);
    }
    for (const field of drift.tsOnly) {
      violations.push(`drift: ${drift.struct}.${field} exists in TS but Rust never sends it (renamed or deleted backend-side?)`);
    }
  }
  for (const drift of typeDrifts) {
    // Only when the types really differ: a presence-only mismatch used to
    // print "type mismatch (Rust ReleaseInfo[]; TS ReleaseInfo[])", naming two
    // identical types and hiding the actual problem in the next line.
    if (drift.rustType !== drift.tsType) {
      violations.push(
        `drift: ${drift.struct}.${drift.field} type mismatch (Rust ${drift.rustType}; TS ${drift.tsType})`,
      );
    }
    if (drift.rustOptional && !drift.tsOptional) {
      violations.push(
        `drift: ${drift.struct}.${drift.field} may be absent from Rust but is required in TS`,
      );
    }
  }

  return {
    rustCount: rust.structs.size,
    tsCount: ts.interfaces.size,
    fieldCount,
    driftCount: drifts.length,
    typeDriftCount: typeDrifts.length,
    typeDrifts,
    drifts,
    violations,
    ok: violations.length === 0,
  };
}

/**
 * @param {ReturnType<typeof runTypeCheck>} result
 * @param {string} rustLabel
 * @param {string} tsLabel
 */
export function formatReport(result, rustLabel, tsLabel, title = "Coverage IPC type check (Rust structs <-> TS interfaces)") {
  const lines = [
    title,
    "",
    // A3's aligner, same as check-ipc-contract: widths come from the labels,
    // so the "drifted field types" row can no longer be a space out of line.
    ...alignRows([
      { label: "rust structs checked", value: String(result.rustCount), note: rustLabel },
      { label: "ts interfaces checked", value: String(result.tsCount), note: tsLabel },
      { label: "fields compared", value: String(result.fieldCount) },
      { label: "drifted structs", value: String(result.driftCount) },
      { label: "drifted field types", value: String(result.typeDriftCount) },
    ]),
  ];
  /**
   * @param {string} title
   * @param {string[]} items
   */
  const detail = (title, items) => {
    if (items.length === 0) return;
    lines.push("", `  ${title}:`);
    for (const item of items) lines.push(`    - ${item}`);
  };
  detail("violations", result.violations);
  lines.push("", result.ok ? "OK: type contract holds." : "FAIL: type contract violated.");
  return lines.join("\n");
}

/**
 * Human title for a contract label, used only when a contract fails and its
 * full report is printed.
 * @param {string} label
 */
function titleFor(label) {
  return `${label.charAt(0).toUpperCase()}${label.slice(1)} IPC type check`;
}

/**
 * @param {string[]} argv
 */
function parseArgs(argv) {
  const opts = { rustPath: DEFAULT_RUST_SOURCE, tsPath: DEFAULT_TS_SOURCE, json: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--rust") opts.rustPath = path.resolve(argv[++i]);
    else if (arg === "--ts") opts.tsPath = path.resolve(argv[++i]);
    else throw new Error(`unknown argument: ${arg}`);
  }
  return opts;
}

/**
 * @param {string[]} [argv]
 */

/** Backlog A2: asking for help is not an error, so this exits 0. */
export function usage() {
  return formatUsage({
    name: "check-coverage-types",
    summary: "Verify Rust serde structs and TypeScript interfaces agree field-for-field and wire-type-for-wire-type.",
    flags: [
      { flag: "--rust <path>".replace(/^"|"$/g, ""), description: "Rust source to read the serde structs from" },
      { flag: "--ts <path>".replace(/^"|"$/g, ""), description: "TypeScript source to read the interfaces from" },
      { flag: "--help, -h".replace(/^"|"$/g, ""), description: "print this message and exit 0" }
    ],
    exits: "0 the contract holds · 1 drift was found · 2 the check could not run",
  });
}

export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  /** @type {{ rustPath: string, tsPath: string, json: boolean }} */
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    console.error(`check-coverage-types: ${/** @type {Error} */ (err).message}`);
    return 2;
  }

  // An explicit --rust/--ts pair checks only the coverage contract on those
  // scratch copies (how the tests simulate drift), and keeps the single
  // detailed report. With no flags every contract in CONTRACTS runs.
  const explicit = opts.rustPath !== DEFAULT_RUST_SOURCE || opts.tsPath !== DEFAULT_TS_SOURCE;
  const contracts = explicit
    ? [{ label: "coverage", ...opts, structs: CHECKED_STRUCTS }]
    : CONTRACTS;

  let code = 0;
  /** @type {unknown[]} */
  const collected = [];
  /** @type {Array<{ label: string, value: string, note: string }>} */
  const rows = [];
  /** @type {string[]} */
  const failures = [];
  const totals = { structs: 0, fields: 0, drifted: 0, typeDrifted: 0 };

  for (const contract of contracts) {
    const title = `${titleFor(contract.label)} (Rust structs <-> TS interfaces)`;
    /** @type {ReturnType<typeof runTypeCheck>} */
    let result;
    try {
      result = runTypeCheck(contract);
    } catch (err) {
      console.error(`check-coverage-types: internal error: ${/** @type {Error} */ (err).message}`);
      return 2;
    }
    totals.structs += result.rustCount;
    totals.fields += result.fieldCount;
    totals.drifted += result.driftCount;
    totals.typeDrifted += result.typeDriftCount;
    if (opts.json) collected.push({ title, label: contract.label, ...result });
    rows.push({
      label: contract.label,
      value: `${result.rustCount} struct${result.rustCount === 1 ? "" : "s"}, ${result.fieldCount} fields`,
      note: result.ok ? "ok" : "DRIFT",
    });
    // A passing contract needs no detail; a failing one needs all of it, so
    // the noise appears exactly where someone has to act on it.
    if (!result.ok) {
      failures.push(
        formatReport(
          result,
          path.relative(REPO_ROOT, contract.rustPath),
          path.relative(REPO_ROOT, contract.tsPath),
          title,
        ),
      );
      code = 1;
    }
  }

  if (!opts.json) {
    if (explicit) {
      // Single-contract mode keeps the original detailed report either way,
      // so the drift-simulation tests read the same output they always have.
      const only = contracts[0];
      console.log(
        failures[0] ??
          formatReport(
            runTypeCheck(only),
            path.relative(REPO_ROOT, only.rustPath),
            path.relative(REPO_ROOT, only.tsPath),
            `${titleFor(only.label)} (Rust structs <-> TS interfaces)`,
          ),
      );
    } else {
      for (const failure of failures) console.log(failure, "\n");
      console.log(
        [
          "IPC wire type check (Rust serde structs <-> TS interfaces)",
          "",
          ...alignRows([
            { label: "contracts checked", value: String(contracts.length) },
            { label: "structs checked", value: String(totals.structs) },
            { label: "fields compared", value: String(totals.fields) },
            { label: "drifted structs", value: String(totals.drifted) },
            { label: "drifted field types", value: String(totals.typeDrifted) },
          ]),
          "",
          ...alignRows(rows),
          "",
          code === 0 ? "OK: type contract holds." : "FAIL: type contract violated.",
        ].join("\n"),
      );
    }
  }
  if (opts.json) console.log(JSON.stringify(collected, null, 2));
  return code;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
