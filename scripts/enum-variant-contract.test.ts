// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parse } from "svelte/compiler";
import {
  createSourceFile, isArrayLiteralExpression, isAsExpression, isIdentifier, isIndexedAccessTypeNode,
  isLiteralTypeNode, isParenthesizedTypeNode, isPropertySignature, isStringLiteral,
  isTypeAliasDeclaration, isTypeLiteralNode, isTypeQueryNode, isTypeReferenceNode,
  isUnionTypeNode, isVariableStatement, ScriptTarget, SyntaxKind, type Expression, type TypeNode,
} from "typescript";
import { describe, expect, it } from "vitest";

/**
 * Serde enums cross the wire as strings, and `check:types` skips them by
 * design — it compares struct fields. So nothing checked that a Rust variant
 * and its TypeScript literal still spell the same thing.
 *
 * This is the quietest drift there is. Rename a variant and TypeScript keeps
 * compiling: the union still lists a valid string, the comparison just stops
 * matching anything, and a branch silently becomes dead. No type error, no
 * test failure, no crash.
 *
 * Both directions count: an enum Rust only deserializes (a command argument
 * the frontend sends) drifts as quietly as one it only serializes, and fails
 * at the command boundary instead of in a branch.
 */
const RUST_ROOT = fileURLToPath(new URL("../src-tauri/src/", import.meta.url));
const TS_ROOT = fileURLToPath(new URL("../src/", import.meta.url));

/**
 * Rust enums with no same-named TypeScript union, and why.
 * An entry means "the frontend does not branch on this", not "unchecked is
 * fine" — if a UI starts comparing these strings, it needs the named type.
 */
const NO_TS_MIRROR = new Map<string, string>([
  [
    "TranscriptRead",
    "internally tagged enum, not a unit enum; `parseSavedTranscript` in src/lib/terminal/savedTranscript.ts refuses any `state` but the five it knows, pinned by savedTranscript.test.ts and the proto round-trip test",
  ],
  [
    "LegacyStatus",
    "internally tagged enum, not a unit enum; `parseLegacyHosts` in src/lib/terminal/legacySessions.ts reads `state` and turns every state but `listed` into an unlisted host with its reason, pinned by legacySessions.test.ts",
  ],
  [
    "LegacyError",
    "reaches the frontend only as its Display message in a command's error string; nothing branches on the variant",
  ],
  ["CoverageFormat", "the frontend renders `format` as an opaque label and never branches on it"],
  [
    "ResumeReason",
    "why a pressure-relief freeze ended; it is written into the relief's last-action text, which the published status carries as a sentence, and no IPC command or file field carries the variant",
  ],
  [
    "SkipReason",
    "the secret scan's skip reason rides in a `secret_scan_blocked` error's detail; the commit view renders the refusal's message and never branches on the reason",
  ],
  [
    "LandedVia",
    "`gitpulse_landed` is an MCP read tool: its `via` reaches agents over MCP and has no frontend consumer",
  ],
  [
    "WorktreeLayout",
    "`gitpulse_worktree_create` takes `layout` as an MCP string parsed by WorktreeLayout::parse; no IPC command carries it and the frontend never sees it",
  ],
  [
    "LandedReason",
    "`gitpulse_landed` is an MCP read tool: its `reason` code reaches agents over MCP and has no frontend consumer",
  ],
  [
    "UserPresence",
    "the desktop presence probe's answer, passed between Rust modules and over the local approval socket; no IPC command carries it and the frontend never reads it",
  ],
  [
    "ResolveStatus",
    "the outcome of resolving a remote approval, returned to the control-plane relay and the hook socket; no IPC command carries it and the frontend never branches on it",
  ],
  [
    "HookBrokerReply",
    "the reply on the local approval-broker socket to the `permission-bridge` hook process (a separate binary); it never crosses the Tauri IPC boundary",
  ],
  [
    "ControlPlaneOwnerMode",
    "written into `control-plane.lock` for the next lock holder to read; the frontend never sees the owner record",
  ],
  [
    "CodexApprovalPolicy",
    "the host-configured policy `wayloded` hands to `codex app-server` over JSON-RPC stdio; no IPC command carries it",
  ],
  [
    "CodexSandboxMode",
    "the host-configured sandbox `wayloded` hands to `codex app-server` over JSON-RPC stdio; no IPC command carries it",
  ],
  [
    "LandedAtSource",
    "`gitpulse_landed` is an MCP read tool: its `landed_at_source` reaches agents over MCP and has no frontend consumer",
  ],
  [
    "TurnEvent",
    "engine::turn_checkpoint wire type: the hook sends it as `event` inside `desktop::instance::Request::RecordTurnCheckpoint` over the profile's unix socket to the running owner, and `gitpulse_turn_checkpoints` returns it to agents over MCP; it has no frontend consumer (capture, list and diff only, no UI)",
  ],
  [
    "CaptureOutcome",
    "engine::turn_checkpoint wire type: the app answers the hook's `Request::RecordTurnCheckpoint` with it and `gitpulse_turn_checkpoints` returns it to agents over MCP; no frontend consumer reads it (no turn checkpoint UI)",
  ],
  [
    "PrWorktreeRefusalCode",
    "refusals stay typed in Rust until the command edge, which sends only the message (`From<PrWorktreeError> for CommandError`); the frontend never receives the code",
  ],
  ["ManviActionKind", "activity labels are produced by the frontend, not parsed from the backend"],
  [
    "PermissionDecision",
    "a `gitpulse-hook` wire type: it is serialized to the agent host's hook protocol on stdout, never to this app's frontend, and its spelling is fixed by that protocol rather than by us",
  ],
  [
    "RebaseActionKind",
    "modelled in the UI as PlannerAction plus a separate wire union, because Reword carries a payload and serializes as an object rather than a bare string",
  ],
  [
    "CapabilityAnswer",
    "process-local cache only; IPC returns ToolStatus.installed / reason, never this enum",
  ],
  [
    "ReleaseAvailability",
    "internal ladder probe; the wizard sees RungStatus.available / block, never this enum",
  ],
  [
    "SigningKind",
    "part of `cmd_system_permissions_status`'s snapshot, which no frontend code calls yet (the command is among the orphaned permission commands); when a permissions view consumes it, it needs the named union",
  ],
  [
    "PermissionStatus",
    "part of `cmd_system_permissions_status`'s snapshot, which no frontend code calls yet (the command is among the orphaned permission commands); when a permissions view branches on a status, it needs the named union",
  ],
  [
    "SystemSettingsPane",
    "the `settings_pane` hint in `cmd_system_permissions_status`'s snapshot, which no frontend code calls yet (the command is among the orphaned permission commands); when a view opens a pane from it, it needs the named union",
  ],
  [
    "ConfigPathStaleReason",
    "ToolConfigView.stale.reason is typed as string in TS; the UI does not branch on the variant",
  ],
  [
    "Request",
    "desktop::instance wire type: a second GitPulse launch sends it to the running owner over the profile's unix socket; both ends are Rust, and it never reaches the frontend. The terminal host's `terminal::host::proto::Request` is the same kind of type: app to gitpulse-ptyd, Rust at both ends",
  ],
  [
    "OrchestrateCall",
    "terminal::orchestrate wire type: gitpulse-mcp and `gitpulse-hook term` send it inside `desktop::instance::Request::TerminalOrchestrate` over the profile's unix socket to the running owner; both ends are Rust, and the frontend sees only the `TerminalChildSpawnedPayload` and `TerminalOpenFileRequestPayload` event structs",
  ],
  [
    "HostFrame",
    "terminal::host::proto wire type: gitpulse-ptyd to the app over the terminal host socket; both ends are Rust, and the frontend sees only the Tauri events and channel bytes the app makes of it",
  ],
  [
    "Place",
    "part of a terminal host spawn request (app to gitpulse-ptyd); the frontend spawns with repoPath/startDir or a task run id and never sees it",
  ],
  [
    "LaneRole",
    "campaign model (engine/campaign_formal.rs): read by agents over MCP (`waylode_campaign_audit`, waylode://campaign) and by the waylode-worktree CLI; no Tauri command returns it and the frontend has no consumer",
  ],
  [
    "LeaseMode",
    "campaign model (engine/campaign_formal.rs): read by agents over MCP (`waylode_campaign_audit`, waylode://campaign) and by the waylode-worktree CLI; no Tauri command returns it and the frontend has no consumer",
  ],
  [
    "LeaseScope",
    "campaign model (engine/campaign_formal.rs): read by agents over MCP (`waylode_campaign_audit`, waylode://campaign) and by the waylode-worktree CLI; no Tauri command returns it and the frontend has no consumer",
  ],
  [
    "CampaignViolation",
    "campaign audit findings (engine/campaign_formal.rs): reported to agents over MCP (`waylode_campaign_audit`) and by the waylode-worktree CLI; no Tauri command returns them and the frontend has no consumer",
  ],
  [
    "LiveRefreshKind",
    "devmap live-refresh outcome (devmap/live.rs): reaches agents as `devmap_refresh.kind` in the waylode-worktree CLI's JSON answer; no Tauri command returns it and the frontend has no consumer",
  ],
  // Argument-only enums found when this check began reading `Deserialize`
  // enums. Each is a known gap, named rather than fixed here.
  [
    "BrowserGo",
    "argument to `cmd_browser_go`; the frontend spells it `HistoryStep` in src/lib/browser/browserSession.ts, a different name, so this check cannot pair them (renaming one side would bring it under the check)",
  ],
  [
    "ExitAnswer",
    "argument to `cmd_exit_request_answer`; App.svelte sends the literals `\"seen\"` and `\"cancel\"` inline with no named type (App.test.ts pins `answer: \"seen\"`)",
  ],
  [
    "ScanDepth",
    "argument to `cmd_list_worktrees`; callers pass `\"listing\"`, `\"dirty\"` or `\"full\"` inline with no named type",
  ],
  [
    "MountSpec",
    "internal untagged JSONC parser enum in `isolation/devcontainer.rs` (`Str` / `Obj`); never crosses IPC",
  ],
  // Enums p7b added on the Rust side (runner, campaigns, best-of-N, ACP, session identity, ...):
  // each was checked to stay off the frontend's branching surface, for the reason given.
  [
    "AcpError",
    "Agent Client Protocol error spoken between Waylode and an ACP agent process (acp/, used by mavi/codex.rs); it never crosses the Tauri IPC boundary",
  ],
  [
    "ContentBlock",
    "Agent Client Protocol message shape (acp/protocol.rs) exchanged with the agent process over stdio; it never crosses the Tauri IPC boundary",
  ],
  [
    "StopReason",
    "Agent Client Protocol turn-end reason (acp/protocol.rs) read by mavi/codex.rs; it never crosses the Tauri IPC boundary",
  ],
  [
    "SessionUpdate",
    "Agent Client Protocol notification shape (acp/protocol.rs) consumed by mavi/codex.rs; it never crosses the Tauri IPC boundary",
  ],
  [
    "PermissionOptionKind",
    "Agent Client Protocol permission option kind (acp/protocol.rs) answered inside mavi/codex.rs; it never crosses the Tauri IPC boundary",
  ],
  [
    "PermissionOutcome",
    "Agent Client Protocol permission answer (acp/protocol.rs) sent to the agent process; it never crosses the Tauri IPC boundary",
  ],
  [
    "CampaignDagError",
    "converted into a CommandError message at the campaign command boundary; the frontend shows the message and never branches on the variant",
  ],
  [
    "CowBackend",
    "rides in PlatformInfo inside the DiagnosticsBundle that desktop/diagnostics.rs serializes into the receipt's bundle_json string; the frontend copies or downloads that text and never parses it",
  ],
  [
    "PlaybookSkipReason",
    "internal to github/ci_watch_playbook.rs: no command or event returns it, so no frontend code can see the variant",
  ],
  [
    "PlaybookEvaluation",
    "internal to github/ci_watch_playbook.rs: no command or event returns it, so no frontend code can see the variant",
  ],
  [
    "SecretCopyCategory",
    "produced by leak_scan/worktree_include.rs scan_worktree_include, which only tests call; no command returns it to the frontend",
  ],
  [
    "SandboxBackend",
    "procguard sandbox support rides in SandboxSupport, which only the CLI (cli/status.rs, cli/doctor.rs) and the daemon socket protocol (daemon/protocol.rs host info) serialize; no Tauri command or event carries it",
  ],
  [
    "Code",
    "runner refusal code (runner/error.rs): RunnerRefusal is not serde and reaches the frontend only as the `[code]` prefix of a CommandError message; no frontend code parses that prefix or compares the code strings",
  ],
  [
    "RemotePosture",
    "runner transport internals: carried only by structs inside runner/transport (UnidirectionalTrustBoundary, ExecRequest, RemoteExecSpec, MachineStatusSnapshot), none of which a command or event returns",
  ],
  [
    "ClipboardPolicy",
    "runner transport setting applied in the backend (runner/transport/mod.rs); no command or event returns the variant",
  ],
  [
    "FileUriResolution",
    "runner transport setting applied in the backend (runner/transport/mod.rs); no command or event returns the variant",
  ],
  [
    "BootstrapTool",
    "remote bootstrap internals of runner/transport/remote_ops.rs; no command or event returns the variant",
  ],
  [
    "LinuxArch",
    "remote bootstrap internals of runner/transport/remote_ops.rs (target architecture probe); no command or event returns the variant",
  ],
  [
    "BootstrapTrigger",
    "remote bootstrap internals of runner/transport/remote_ops.rs; no command or event returns the variant",
  ],
  [
    "BootstrapFallback",
    "remote bootstrap internals of runner/transport/remote_ops.rs; no command or event returns the variant",
  ],
  [
    "MachineConnectionState",
    "runner transport supervisor state (runner/transport/supervisor.rs) kept in the backend; no command or event returns the variant",
  ],
  [
    "DisconnectCause",
    "runner transport supervisor detail (runner/transport/supervisor.rs) kept in the backend; no command or event returns the variant",
  ],
  [
    "ViaTransport",
    "runner transport selection internal to runner/transport/via.rs; no command or event returns the variant",
  ],
  [
    "AttemptTarget",
    "declared in runner/types.rs but not carried by any command or event payload, so the frontend cannot see it",
  ],
  [
    "TaskSourceKind",
    "lives in the task_source module (NormalizedExternalTask, SourceSyncReport), which nothing outside task_source/ references, so no command or event carries it",
  ],
  [
    "Workspace",
    "session identity field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend; the TS Workspace interface is unrelated",
  ],
  [
    "Placement",
    "session identity field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend; the TS Placement type is unrelated",
  ],
  [
    "SandboxEngine",
    "session identity field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "ContainerRuntime",
    "session identity field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "Isolation",
    "session identity field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "Egress",
    "session identity field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "Gate",
    "session identity gate (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "ProviderSandbox",
    "session identity field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "GateState",
    "SessionObserved field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "Connection",
    "SessionObserved field (terminal/session_identity.rs), held in the in-memory SessionPosture of a terminal record (terminal/orchestrate.rs `posture`); no command or event serializes it to the frontend",
  ],
  [
    "WatchDegradationKind",
    "rides in watcher RepoWatchDiagnostic, whose only producer watch_diagnostics (watcher/mod.rs) has no caller; no command or event returns it",
  ],
  [
    "RateWaitReason",
    "rides in workbench RateLimitWait, used only by rate_governor.rs helpers (dead code outside tests); no command or event returns it",
  ],
  [
    "MaintenanceTask",
    "the git maintenance task names engine/maintenance.rs schedules from trigger_background_maintenance (a fire-and-forget worker on a trusted repository); its run outcome is discarded, no IPC command or MCP tool carries it and no frontend reads it",
  ],
  [
    "MaintenanceSkipReason",
    "part of the background git maintenance outcome (engine/maintenance.rs), which trigger_background_maintenance discards; no IPC command carries it and no frontend reads it",
  ],
  [
    "MaintenanceTaskStatus",
    "part of the background git maintenance outcome (engine/maintenance.rs), which trigger_background_maintenance discards; no IPC command carries it and no frontend reads it",
  ],
  [
    "FusionOutcome",
    "the Study 007 research prototype (engine/research_patch_fusion), compiled only with the research-patch-fusion Cargo feature, gated behind WAYLODE_RESEARCH_PATCH_FUSION=1 and wired to no IPC command, MCP tool or frontend",
  ],
  [
    "FusionError",
    "the Study 007 research prototype (engine/research_patch_fusion), compiled only with the research-patch-fusion Cargo feature, gated behind WAYLODE_RESEARCH_PATCH_FUSION=1 and wired to no IPC command, MCP tool or frontend",
  ],
  [
    "FusionMaterializationPath",
    "the Study 007b research prototype hook (engine/best_of_n), compiled only with the research-patch-fusion Cargo feature, gated behind WAYLODE_RESEARCH_PATCH_FUSION=1 and wired to no IPC command, MCP tool or frontend",
  ],
  [
    "WatchdogError",
    "the Study 008 consolidated research prototype (engine/research_watchdog), compiled only with the research-watchdog Cargo feature and gated behind WAYLODE_RESEARCH_WATCHDOG=1",
  ],
  [
    "WatchdogFindingKind",
    "the Study 008 consolidated research prototype (engine/research_watchdog), compiled only with the research-watchdog Cargo feature and gated behind WAYLODE_RESEARCH_WATCHDOG=1",
  ],
  [
    "WatchdogSeverity",
    "the Study 008 consolidated research prototype (engine/research_watchdog), compiled only with the research-watchdog Cargo feature and gated behind WAYLODE_RESEARCH_WATCHDOG=1",
  ],
  [
    "PushTrigger",
    "the Study 008 consolidated research prototype (engine/research_watchdog), compiled only with the research-watchdog Cargo feature and gated behind WAYLODE_RESEARCH_WATCHDOG=1",
  ],
  [
    "PackEntryKind",
    "manifest entry kind inside the offline `waylode workspace pack` / `unpack` archive format (workspace_pack.rs); both writer and reader are Rust CLI code, and no Tauri IPC command or event carries it to the frontend",
  ],
  [
    "PrPlanActionKind",
    "the PR orchestration plan (src-tauri/src/github/orchestrate.rs) is served to local Rust/CLI/MCP callers only; no frontend module reads a plan action",
  ],
  [
    "LabsEntitlementState",
    "parsed from the Labs entitlement broker's HTTP answer and the signed token (desktop/updater.rs) and consulted inside the updater commands, which take `entitlement_token` and return a refusal only as an error message; no command or event payload carries the state",
  ],
  [
    "DowngradeReason",
    "built inside `cmd_updater_check` from its `confirm_labs_to_oss_downgrade` boolean or a revoked entitlement and passed to the updater as a function argument; no command or event payload carries it",
  ],
  [
    "DowngradePolicy",
    "built inside `cmd_updater_check` from its `confirm_labs_to_oss_downgrade` boolean and passed to the updater as a function argument; no struct field holds it, so no command or event payload carries it",
  ],
  [
    "DevmapAstCheckKind",
    "the Study 009 research prototype (engine/research_semantic_collision), compiled only with the research-semantic-collision Cargo feature, gated behind WAYLODE_RESEARCH_SEMANTIC_COLLISION=1 and used only by research_runtime soak trials; `cmd_research_runtime_status` reports per-study flags and counts, never this enum",
  ],
  [
    "SemanticCollisionError",
    "the Study 009 research prototype (engine/research_semantic_collision), compiled only with the research-semantic-collision Cargo feature, gated behind WAYLODE_RESEARCH_SEMANTIC_COLLISION=1 and used only by research_runtime soak trials; no IPC command returns it",
  ],
  [
    "BreakingRisk",
    "the Study 009 research prototype (engine/research_semantic_collision), compiled only with the research-semantic-collision Cargo feature, gated behind WAYLODE_RESEARCH_SEMANTIC_COLLISION=1 and used only by research_runtime soak trials; no IPC command returns it",
  ],
  [
    "ComplexityTier",
    "the Study 010 research prototype (engine/research_task_routing), compiled only with the research-task-routing Cargo feature, gated behind WAYLODE_RESEARCH_TASK_ROUTING=1 and used only by research_runtime soak trials; no IPC command returns it",
  ],
  [
    "TaskRoutingError",
    "the Study 010 research prototype (engine/research_task_routing), compiled only with the research-task-routing Cargo feature, gated behind WAYLODE_RESEARCH_TASK_ROUTING=1; it becomes a CommandError message at its one boundary and no IPC command returns the variant",
  ],
  [
    "AstMatchKind",
    "returned by `ast_dedup::compare_diff_fingerprints` and matched inside github/orchestrate.rs, which turns it into a PrAdvisoryMatchKind before anything is serialized; no serialized struct holds it",
  ],
  [
    "RadarCheckTarget",
    "the collision radar PR-check publisher (github/mod.rs `publish_radar_pr_check*`) picks the GitHub endpoint with it; its RadarPublishOutcome has no caller outside github/mod.rs and its tests, so no command, event or MCP tool returns it",
  ],
  [
    "SigningFormat",
    "the host git-signing broker (isolation/git_signing_broker.rs) receives the format as a string on its lane socket and keeps the parsed enum in the backend; no command or event carries it",
  ],
  [
    "GitObjectKind",
    "the host git-signing broker (isolation/git_signing_broker.rs) classifies the payload it is asked to sign; its audit entry stores the kind as a string, and no command or event carries the enum",
  ],
  [
    "SigningDecision",
    "rides in SigningAuditEntry, kept in the git-signing broker's in-memory audit ring (isolation/git_signing_broker.rs) that only tests snapshot; no command or event returns it",
  ],
  [
    "RunnerTransport",
    "how a registered runner is reached (runner/provision.rs), stored in runners.json and the provisioner's Registration; `cmd_runner_list` and `cmd_provision_create` return RunnerView, which carries `target` and not the transport",
  ],
  [
    "AssetFormat",
    "how a pinned sidecar release asset is packaged, read from the signed release manifest and lockfile (tool_install/release.rs) and applied while unpacking; tool commands report ToolStatus and never the asset format",
  ],
  [
    "StoreKind",
    "manifest entry kind inside the offline `waylode workspace export` / `import` archive (workspace/migrate.rs); both writer and reader are the Rust CLI (cli/workspace.rs), and no Tauri IPC command or event carries it",
  ],
]);

/** serde's rename_all, for the rules this repo uses. */
function serializedName(variant: string, rule: string | undefined): string {
  if (rule === "lowercase") return variant.toLowerCase();
  if (rule === "snake_case") return variant.replace(/(?<!^)(?=[A-Z])/g, "_").toLowerCase();
  // MergeMode spells its variants as git spells the flags (`ff-only`, `no-ff`).
  if (rule === "kebab-case") return variant.replace(/(?<!^)(?=[A-Z])/g, "-").toLowerCase();
  // Used by the hook wire types, whose field and variant names are fixed by the
  // host's hook protocol rather than by this repo.
  if (rule === "camelCase") return variant.charAt(0).toLowerCase() + variant.slice(1);
  if (rule === undefined) return variant;
  throw new Error(`unsupported rename_all on an enum: ${rule}`);
}

function walk(dir: string, exts: string[]): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...walk(full, exts));
    else if (entry.isFile() && exts.some((e) => entry.name.endsWith(e)) && !/\.(test|spec)\./.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

/** Directory walks and file reads the contract helpers have issued. */
const treeIo = { walks: 0, reads: 0 };

interface TreeFile {
  file: string;
  source: string;
  /** The Svelte script text, extracted the first time an enum needs it. */
  script?: string;
}

const trees = new Map<string, TreeFile[]>();

/**
 * Every file under `root` with the given extensions, read once per test file.
 * Each enum is looked up against the same tree, so walking and reading it per
 * enum made the cost enums x files, which Windows file opens turned into
 * 70-100 s. Order is walk()'s, so the first match is unchanged. Fixture roots
 * are fresh temp directories, so keying on the path never serves stale text.
 */
function readTree(root: string, exts: string[]): TreeFile[] {
  const key = JSON.stringify([root, exts]);
  let files = trees.get(key);
  if (!files) {
    treeIo.walks++;
    files = walk(root, exts).map((file) => {
      treeIo.reads++;
      return { file, source: readFileSync(file, "utf8") };
    });
    trees.set(key, files);
  }
  return files;
}

function balanced(source: string, from: number): string {
  const open = source.indexOf("{", from);
  if (open === -1) return "";
  let depth = 0;
  for (let i = open; i < source.length; i += 1) {
    if (source[i] === "{") depth += 1;
    else if (source[i] === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(open + 1, i);
    }
  }
  return "";
}

interface RustEnum {
  /** Unit variants, as they appear on the wire. */
  unit: string[];
  /** Variants carrying data — serialized as `{ Name: ... }`, not a string. */
  withData: string[];
  /**
   * The `#[serde(tag = "...")]` field, for internally tagged enums.
   *
   * These serialize a struct variant FLAT — `{"kind":"add","name":...}` — so
   * the variant name still crosses the wire as a bare string, just in a named
   * field rather than as the whole value. Without knowing that, a tagged enum
   * looks like drift in both directions at once: every variant reads as
   * data-carrying on the Rust side while the TS union plainly lists its tag
   * literal, so the checker reports "TS accepts add; Rust never sends them"
   * about a pair that agrees exactly.
   */
  tag?: string;
}

function rustEnums(root = RUST_ROOT): Map<string, RustEnum> {
  const found = new Map<string, RustEnum>();
  for (const { source } of readTree(root, [".rs"])) {
    for (const match of source.matchAll(/((?:#\[[^\]]*\]\s*)*)pub enum (\w+)\s*\{/g)) {
      // `Deserialize` does not contain `Serialize` (capital S), so both are named.
      if (!/\b(?:Serialize|Deserialize)\b/.test(match[1])) continue;
      const rule = /rename_all\s*=\s*"([^"]+)"/.exec(match[1])?.[1];
      const tag = /\btag\s*=\s*"([^"]+)"/.exec(match[1])?.[1];
      const body = balanced(source, match.index ?? 0);
      const unit: string[] = [];
      const withData: string[] = [];
      for (const variant of body.matchAll(/^\s*([A-Z]\w*)(\s*[({])?/gm)) {
        // An internally tagged enum puts every variant's name in the tag
        // field as a plain string, so all of them are compared as unit
        // variants regardless of the data they carry alongside.
        const carriesData = Boolean(variant[2]) && tag === undefined;
        (carriesData ? withData : unit).push(serializedName(variant[1], rule));
      }
      found.set(match[2], { unit, withData, tag });
    }
  }
  return found;
}

/** Resolve local union aliases without confusing payload strings with variants. */
function typeAliasLiterals(source: string, name: string, tag?: string): Set<string> | null {
  const parsed = createSourceFile("enum-contract.ts", source, ScriptTarget.Latest);
  const aliases = new Map(parsed.statements.filter(isTypeAliasDeclaration)
    .map((declaration) => [declaration.name.text, declaration.type]));
  const root = aliases.get(name);
  if (!root) return null;
  // `const NAME = ["a", "b"] as const`: the const tuple a union is derived from
  // as `(typeof NAME)[number]`, so the list is written once and the type cannot
  // drift from it.
  const tuples = new Map<string, string[]>();
  const stringArray = (expression: Expression): string[] | null => {
    const inner = isAsExpression(expression) ? expression.expression : expression;
    if (!isArrayLiteralExpression(inner)) return null;
    const strings = inner.elements.filter(isStringLiteral);
    return strings.length === inner.elements.length ? strings.map((element) => element.text) : null;
  };
  for (const statement of parsed.statements.filter(isVariableStatement)) {
    for (const declaration of statement.declarationList.declarations) {
      if (!isIdentifier(declaration.name) || !declaration.initializer) continue;
      const values = stringArray(declaration.initializer);
      if (values) tuples.set(declaration.name.text, values);
    }
  }
  const literals = new Set<string>();
  const active = new Set([name]);
  let visited = 0;
  const visit = (node: TypeNode, tagField: string | undefined, depth: number): void => {
    if (++visited > 10_000) throw new Error(`${name}: union expansion exceeds the 10000-node budget`);
    if (depth > 64) throw new Error(`${name}: union expansion exceeds depth 64`);
    if (isUnionTypeNode(node)) {
      node.types.forEach((child) => visit(child, tagField, depth + 1));
    } else if (isParenthesizedTypeNode(node)) {
      visit(node.type, tagField, depth + 1);
    } else if (
      isIndexedAccessTypeNode(node)
      && node.indexType.kind === SyntaxKind.NumberKeyword
      && isParenthesizedTypeNode(node.objectType)
      && isTypeQueryNode(node.objectType.type)
      && isIdentifier(node.objectType.type.exprName)
    ) {
      const tuple = tuples.get(node.objectType.type.exprName.text);
      if (!tuple) throw new Error(`${name}: no const string tuple named ${node.objectType.type.exprName.text}`);
      tuple.forEach((value) => literals.add(value));
    } else if (isLiteralTypeNode(node) && isStringLiteral(node.literal)) {
      literals.add(node.literal.text);
    } else if (isTypeReferenceNode(node) && isIdentifier(node.typeName) && !node.typeArguments?.length) {
      const reference = node.typeName.text;
      if (active.has(reference)) throw new Error(`${name}: cyclic union alias ${reference}`);
      const target = aliases.get(reference);
      if (!target) throw new Error(`${name}: unresolved local union alias ${reference}`);
      active.add(reference);
      visit(target, tagField, depth + 1);
      active.delete(reference);
    } else if (isTypeLiteralNode(node)) {
      // Untagged objects are payload variants; neither their keys nor their
      // field values represent bare enum strings.
      if (tagField === undefined) return;
      const member = node.members.find((candidate) => isPropertySignature(candidate)
        && (isIdentifier(candidate.name) || isStringLiteral(candidate.name))
        && candidate.name.text === tagField);
      if (!member || !isPropertySignature(member) || !member.type || member.questionToken) {
        throw new Error(`${name}: object variant is missing required tag ${tagField}`);
      }
      visit(member.type, undefined, depth + 1);
    } else {
      throw new Error(`${name}: unsupported enum union member ${node.getText(parsed)}`);
    }
  };
  visit(root, tag, 0);
  return literals;
}

describe("TypeScript enum contract extraction", () => {
  it("follows nested and parenthesized local aliases", () => {
    const source = `type Base = 'Ours' | "Theirs";
      type Whole = (Base | "WorkingTree");
      export type Choice = { Chunks: string[] } | Whole | "StageOnly";`;
    expect([...typeAliasLiterals(source, "Choice") ?? []].sort())
      .toEqual(["Ours", "StageOnly", "Theirs", "WorkingTree"]);
  });

  it("does not mistake quoted payload keys or values for bare enum variants", () => {
    expect([...typeAliasLiterals(`type Choice = "Unit" | { "Chunks": "payload" };`, "Choice") ?? []])
      .toEqual(["Unit"]);
  });

  it("extracts only the declared tag across multiline object variants", () => {
    const source = `type Kind = "add" | 'remove';
      type Edit = { "kind": Kind; text: "not;a;tag" } | { kind: "rename"; name: string };`;
    expect([...typeAliasLiterals(source, "Edit", "kind") ?? []].sort()).toEqual(["add", "remove", "rename"]);
  });

  it("reports unresolved aliases and cycles rather than treating them as empty coverage", () => {
    expect(() => typeAliasLiterals(`type Choice = Missing | "Unit";`, "Choice")).toThrow(/Missing/);
    expect(() => typeAliasLiterals(`type A = B; type B = A;`, "A")).toThrow(/cyclic/i);
  });

  it("bounds expansion depth and distinguishes a missing declaration", () => {
    const source = Array.from({ length: 100 }, (_, i) => `type T${i} = T${i + 1};`).join("\n") + `type T100 = "end";`;
    expect(() => typeAliasLiterals(source, "T0")).toThrow(/depth/i);
    expect(typeAliasLiterals(`type Other = "Unit";`, "Choice")).toBeNull();
  });

  it("bounds repeated alias expansion as well as depth", () => {
    const source = Array.from({ length: 14 }, (_, i) => `type T${i} = T${i + 1} | T${i + 1};`).join("\n") + `type T14 = "end";`;
    expect(() => typeAliasLiterals(source, "T0")).toThrow(/budget/i);
  });
});

/** String literals in the TS union named `name`, if one exists. */
function tsUnion(name: string, tag?: string, root = TS_ROOT): { literals: Set<string>; file: string } | null {
  for (const entry of readTree(root, [".ts", ".svelte"])) {
    const { file, source } = entry;
    if (!new RegExp(`\\btype\\s+${name}\\s*=`).test(source)) continue;
    let script = entry.script ?? source;
    if (entry.script === undefined && file.endsWith(".svelte")) {
      // Only Svelte's top-level module/instance scripts declare component
      // types. Comments, nested markup and similarly named tags do not.
      const component = parse(source, { modern: true, filename: file });
      script = [component.module, component.instance].flatMap((block) => {
        if (!block) return [];
        const content = block.content;
        if (!("start" in content) || typeof content.start !== "number"
          || !("end" in content) || typeof content.end !== "number") {
          throw new Error(`Missing Svelte script source span in ${file}`);
        }
        return [source.slice(content.start, content.end)];
      }).join("\n");
      entry.script = script;
    }
    const literals = typeAliasLiterals(script, name, tag);
    if (literals === null) continue;
    return {
      literals,
      file: path.relative(root, file).split(path.sep).join("/"),
    };
  }
  return null;
}

describe("enum contract tree reads", () => {
  // Windows file opens are slow (Defender), so cost must be files, not
  // enums x files: the tree is walked and read once per root, however many
  // enums are looked up against it.
  it("walks and reads each tree once, however many enums it is asked about", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-enum-contract-"));
    try {
      const names = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"];
      names.forEach((n, i) => {
        writeFileSync(path.join(root, `${n}.${i % 2 === 0 ? "ts" : "svelte"}`),
          i % 2 === 0 ? `export type ${n} = "${n.toLowerCase()}";`
            : `<script lang="ts">type ${n} = "${n.toLowerCase()}";</script>`);
      });
      writeFileSync(path.join(root, "Ignored.test.ts"), `type Zeta = "zeta";`);
      const before = { ...treeIo };
      for (const n of [...names, ...names]) expect(tsUnion(n, undefined, root)?.literals.has(n.toLowerCase())).toBe(true);
      expect(tsUnion("Zeta", undefined, root)).toBeNull();
      expect(treeIo.walks - before.walks).toBe(1);
      expect(treeIo.reads - before.reads).toBe(names.length);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("walks and reads the Rust tree once per root", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-enum-contract-"));
    try {
      writeFileSync(path.join(root, "a.rs"), "#[derive(Serialize)]\npub enum One {\n  A,\n}\n");
      writeFileSync(path.join(root, "b.rs"), "#[derive(Serialize)]\npub enum Two {\n  B,\n}\n");
      const before = { ...treeIo };
      expect([...rustEnums(root).keys()].sort()).toEqual(["One", "Two"]);
      expect([...rustEnums(root).keys()].sort()).toEqual(["One", "Two"]);
      expect(treeIo.walks - before.walks).toBe(1);
      expect(treeIo.reads - before.reads).toBe(2);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("Svelte enum contract extraction", () => {
  it.each([
    { name: "plain TypeScript", file: "Choice.ts", source: `type Choice = "Unit";`, expected: ["Unit"] },
    { name: "instance script", source: `<script lang="ts">type Choice = "Unit";</script>`, expected: ["Unit"] },
    { name: "module and instance aliases", source: `<script module lang="ts">type Base = "Unit";</script>
      <script lang="ts">type Choice = Base | "Other";</script>`, expected: ["Other", "Unit"] },
    { name: "quoted greater-than attribute", source: `<script lang="ts" data-note="a > b">type Choice = "Unit";</script>`, expected: ["Unit"] },
    { name: "closing-tag whitespace", source: `<script lang="ts">type Choice = "Unit";</script >`, expected: ["Unit"] },
    { name: "commented-out script", source: `<!-- <script lang="ts">type Choice = "Fake";</script> -->`, expected: null },
    { name: "comment after a real script", source: `<script lang="ts">type Choice = "Unit";</script>
      <!-- <script lang="ts">type Choice = "Fake";</script> -->`, expected: ["Unit"] },
    { name: "nested script in markup", source: `<div><script>type Choice = "Fake";</script></div>`, expected: null },
    { name: "uppercase component, not a Svelte script", source: `<SCRIPT>type Choice = "Fake";</SCRIPT>`, expected: null },
    { name: "similarly named element", source: `<script-example>type Choice = "Fake";</script-example>`, expected: null },
    { name: "no script", source: `<p>type Choice = "Fake";</p>`, expected: null },
    { name: "empty component", source: "", expected: null },
  ])("reads $name using component syntax", ({ file = "Choice.svelte", source, expected }) => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-enum-contract-"));
    try {
      writeFileSync(path.join(root, file), source);
      const result = tsUnion("Choice", undefined, root);
      expect(result ? [...result.literals].sort() : null).toEqual(expected);
      if (result) expect(result.file).toBe(file);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("reports malformed components instead of silently skipping their enum", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-enum-contract-"));
    try {
      writeFileSync(path.join(root, "Choice.svelte"), `<script lang="ts">type Choice = "Unit";`);
      expect(() => tsUnion("Choice", undefined, root)).toThrow(/left open/);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

/** Every way a Rust enum's unit variants and its TypeScript union disagree, as readable lines. */
function unitDrift(enums: Map<string, RustEnum>, tsRoot: string): string[] {
  const drift: string[] = [];
  for (const [name, { unit, tag }] of enums) {
    if (NO_TS_MIRROR.has(name)) continue;
    const ts = tsUnion(name, tag, tsRoot);
    if (!ts) {
      drift.push(`${name}: no TypeScript union of this name, and no documented reason`);
      continue;
    }
    const missing = unit.filter((v) => !ts.literals.has(v));
    const extra = [...ts.literals].filter((v) => !unit.includes(v));
    if (missing.length > 0) drift.push(`${name}: Rust sends ${missing.join(", ")}; TS does not accept them`);
    if (extra.length > 0) drift.push(`${name}: TS accepts ${extra.join(", ")}; Rust never sends them`);
  }
  return drift;
}

describe("a const-tuple mirror is compared like any other union", () => {
  const RUST = `#[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum IpcErrorKind {
      Unclassified,
      DeferredUnderLoad,
      StaleStash,
    }`;
  const tuple = (kinds: string[]) => `export const IPC_ERROR_KINDS = [${kinds.map((k) => `"${k}"`).join(", ")}] as const;
    export type IpcErrorKind = (typeof IPC_ERROR_KINDS)[number];`;

  function drift(rust: string, ts: string): string[] {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-enum-drift-"));
    try {
      const rustDir = path.join(root, "rust");
      const tsDir = path.join(root, "ts");
      mkdirSync(rustDir);
      mkdirSync(tsDir);
      writeFileSync(path.join(rustDir, "ipc_error.rs"), rust);
      writeFileSync(path.join(tsDir, "invoke.ts"), ts);
      return unitDrift(rustEnums(rustDir), tsDir);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }

  it("agrees when the tuple lists exactly the variants Rust serialises, spelled in snake_case", () => {
    expect(drift(RUST, tuple(["unclassified", "deferred_under_load", "stale_stash"]))).toEqual([]);
  });

  it("fails when Rust gains a kind the tuple lacks", () => {
    const rust = RUST.replace("StaleStash,\n", "StaleStash,\n      IdentityMissing,\n");
    expect(drift(rust, tuple(["unclassified", "deferred_under_load", "stale_stash"])))
      .toEqual(["IpcErrorKind: Rust sends identity_missing; TS does not accept them"]);
  });

  it("fails when the tuple lists a kind Rust never sends", () => {
    expect(drift(RUST, tuple(["unclassified", "deferred_under_load", "stale_stash", "from_the_future"])))
      .toEqual(["IpcErrorKind: TS accepts from_the_future; Rust never sends them"]);
  });

  it("fails when a variant is renamed on one side only", () => {
    const renamed = drift(RUST.replace("DeferredUnderLoad", "Deferred"), tuple(["unclassified", "deferred_under_load", "stale_stash"]));
    expect(renamed).toEqual([
      "IpcErrorKind: Rust sends deferred; TS does not accept them",
      "IpcErrorKind: TS accepts deferred_under_load; Rust never sends them",
    ]);
  });

  it("compares an enum Rust only deserializes (a command argument) too", () => {
    const argument = RUST.replace("#[derive(Serialize)]", "#[derive(Clone, Copy, Deserialize)]");
    expect(drift(argument, tuple(["unclassified", "deferred_under_load", "stale_stash"]))).toEqual([]);
    expect(drift(argument, tuple(["unclassified", "deferred_under_load", "stale_stashes"]))).toEqual([
      "IpcErrorKind: Rust sends stale_stash; TS does not accept them",
      "IpcErrorKind: TS accepts stale_stashes; Rust never sends them",
    ]);
  });

  it("refuses a union built from a tuple that is not there, rather than reading it as empty", () => {
    expect(() => drift(RUST, `export type IpcErrorKind = (typeof MISSING)[number];`)).toThrow(/MISSING/);
  });
});

// Every case in this block parses the whole Rust and TypeScript tree. Under
// `--coverage` the parsing modules are instrumented as well, which measured
// ~2x for this file (18.7 s -> 29.8 s), so vitest's 5 s default fails cases
// that assert nothing about speed. The budget is set here rather than
// globally: a slow test elsewhere should still be loud.
describe("serde enum variants match their TypeScript unions", { timeout: 30_000 }, () => {
  const enums = rustEnums();

  it("finds the enums to check at all", () => {
    expect(enums.size).toBeGreaterThan(8);
  });

  // Each of these runs a whole-tree checker twice. Under `--coverage` the
  // checker modules are instrumented too, which measured ~2x here
  // (18.7 s -> 29.8 s for this file), so vitest's 5 s default fails a case that
  // asserts nothing about speed. The budget is explicit rather than
  // global: a slow test elsewhere should still be loud.
  it("spells every unit variant the same on both sides", () => {
    expect(unitDrift(enums, TS_ROOT)).toEqual([]);
  });

  it("pins the command error kinds: Rust's IpcErrorKind and invoke.ts's IPC_ERROR_KINDS", () => {
    const rust = enums.get("IpcErrorKind");
    expect(rust, "IpcErrorKind is a serialised Rust enum").toBeDefined();
    expect(NO_TS_MIRROR.has("IpcErrorKind"), "the frontend branches on these").toBe(false);
    const ts = tsUnion("IpcErrorKind");
    expect(ts?.file).toBe("lib/ipc/invoke.ts");
    expect([...(ts?.literals ?? [])].sort()).toEqual([...(rust?.unit ?? [])].sort());
  });

  it("does not let a data-carrying variant masquerade as a bare string", () => {
    // `Reword(String)` serializes as `{ "Reword": "..." }`, never as
    // `"Reword"`. A TS union listing it as a plain literal would typecheck and
    // then fail to deserialize backend-side.
    const wrong: string[] = [];
    for (const [name, { withData, tag }] of enums) {
      if (NO_TS_MIRROR.has(name)) continue;
      const ts = tsUnion(name, tag);
      if (!ts) continue;
      for (const variant of withData) {
        if (ts.literals.has(variant)) {
          wrong.push(`${name}.${variant} carries data but ${ts.file} lists it as a bare string`);
        }
      }
    }
    expect(wrong).toEqual([]);
  });

  it("keeps the no-mirror list from outliving its enums", () => {
    const stale = [...NO_TS_MIRROR.keys()].filter((name) => !enums.has(name));
    expect(stale, "these enums no longer exist").toEqual([]);
  });

  it("gives every no-mirror entry a real reason", () => {
    for (const [name, reason] of NO_TS_MIRROR) {
      expect(reason.length, `${name} needs a reason`).toBeGreaterThan(20);
    }
  });
});
