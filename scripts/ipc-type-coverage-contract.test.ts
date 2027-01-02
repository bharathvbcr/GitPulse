// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { CONTRACTS } from "./check-coverage-types.mjs";
import { ORPHAN_ALLOWLIST } from "./check-ipc-contract.mjs";

/**
 * check:types verifies the payloads listed in its CONTRACTS table. This pins
 * the complement: every named type returned by a `#[tauri::command]` that the
 * table does not cover, with a reason.
 *
 * Without this, the gap is invisible. "OK: type contract holds" would read as
 * "every IPC payload is verified" while a newly added command quietly joined
 * the unchecked set — a check that never ran, reporting the same green as one
 * that ran and passed.
 */
const RUST_ROOT = fileURLToPath(new URL("../src-tauri/src/", import.meta.url));

/**
 * Types that appear in command signatures but are not payload structs.
 *
 * Only language and std containers belong here. `Guarded` sat in this list for
 * a while and did not belong: it is this codebase's own serde struct, with
 * `policy` and `output` fields, riding on 33 commands — excluding it meant the
 * envelope was neither checked nor counted as unchecked.
 */
const NOT_PAYLOADS = new Set(["Result", "Vec", "Option", "String", "HashMap", "Box"]);

/**
 * Unchecked IPC payload types, each with why it cannot be compared today.
 *
 * Every remaining entry has the same cause: the payload is returned by a
 * command the frontend never calls, which check-ipc-contract already tracks in
 * its ORPHAN_ALLOWLIST with a justification each. These defer to that list
 * rather than restating its reasoning, so wiring up a caller updates one place
 * and this test points at the consequence — a payload that now has a consumer
 * and needs a type contract.
 *
 * The types that had TypeScript mirrors under other names (ConflictDoc,
 * StackPayload) or no name at all are no longer here: they were renamed to
 * match their Rust structs and added to CONTRACTS. An earlier version of this
 * list claimed all seven were "consumed inline", which was never verified and
 * was wrong for five of them.
 */
const UNCHECKED = new Map<string, { reason: string; orphanCommand?: string }>([
  [
    "PostLandRestackMode",
    { reason: "unit enum, not a struct: cmd_set_post_land_restack answers with the saved mode; enum-variant-contract.test.ts compares its variants with the TypeScript union of the same name" },
  ],
  [
    "FilePreview",
    { reason: "internally tagged enum, not a struct; the structs its variants carry are the file-preview contract, and `the_wire_shape_is_a_kind_beside_the_fields` in waylode-explorer pins the `kind` tag" },
  ],
  [
    "TranscriptRead",
    { reason: "internally tagged enum, not a struct; parseSavedTranscript in src/lib/terminal/savedTranscript.ts refuses any shape but the known states (found, missing, unreadable, reused, unavailable), pinned by savedTranscript.test.ts and the Rust proto round-trip test" },
  ],
  [
    "ToolConfig",
    { reason: "returned by cmd_config_import, whose only caller (importToolsConfig in src/lib/mods/modStore.ts) discards it: the Profiles pane reports success or the thrown message, and re-reads settings through their own typed commands" },
  ],
  [
    "Value",
    { reason: "serde_json::Value, the portable config export document of cmd_config_export: free-form JSON by design (schema waylode-tools-export/1), read as Record<string, unknown> and re-validated field by field by cmd_config_import before anything is stored. Also the answer of cmd_failure_analysis, built as JSON in src-tauri/src/trace/report.rs: parseFailureAnalysis in src/lib/trace/failureAnalysis.ts refuses any shape but its own, and failureAnalysis.fixture.json is held to both sides by failureAnalysis.test.ts and the Rust commands::trace tests" },
  ],
  [
    "ApprovalView",
    { reason: "its tier field is the Rust runner::approval::Tier (src-tauri/src/runner/approval.rs), mirrored in src/lib/runners/client.ts as ApprovalTier; the struct checker compares type names, and the TS name Tier is already taken by the host-load union in src/lib/stores/hostLoadStore.ts, which enum-variant-contract resolves by name, so a CONTRACTS row would report the rename as drift" },
  ],
  [
    "AutoFetchOutcome",
    { reason: "internally tagged enum, not a struct; parseAutoFetchOutcome in src/lib/repos/autoFetch.ts refuses any shape but the two variants, pinned by autoFetch.test.ts and the Rust auto_fetch test" },
  ],
  [
    "ClaudeCredentialStatus",
    { reason: "the TS interface is the camelCase result of claudeCredentialStatus in src/lib/workbench/claudeKey.ts, not the wire shape: it reads each snake_case key (key_saved, account, account_error, key_store_available, key_store_error) and throws on a malformed answer, pinned by claudeKey.test.ts. A CONTRACTS row would report the renaming as drift." },
  ],
  [
    "GraphVizLoad",
    {
      reason:
        "payload is serde_json::Value from viz::build_payload / map_preview; shape pinned by Rust unit tests and TS GraphVizPayload consumers",
    },
  ],
  // Optional-tools ladder + codeintel/docs surfaces landed ahead of CONTRACTS rows.
  // Each has a TS mirror; add named contracts before removing from this list.
  ["Backlink", { reason: "MarkDev docs IPC; mirrored in src/lib/docs — pending CONTRACTS row" }],
  ["BuildOutcome", { reason: "devmap build/refresh outcome; pending CONTRACTS row" }],
  ["CliStatus", { reason: "devmap CLI probe; pending CONTRACTS row" }],
  ["CloneSourceOutcome", { reason: "mirrored in src/lib/tools/externalTools.ts — pending CONTRACTS row" }],
  ["CodeintelFileSymbols", { reason: "mirrored in src/lib/codeintel/types.ts — expand codeintel CONTRACTS" }],
  ["CodeintelLayeredImpact", { reason: "mirrored in src/lib/codeintel/types.ts — expand codeintel CONTRACTS" }],
  ["CodeintelNeighbors", { reason: "mirrored in src/lib/codeintel/types.ts — expand codeintel CONTRACTS" }],
  ["ConnectOutcome", { reason: "mirrored in src/lib/tools/agentConnect.ts; covered by agentConnect.test.ts" }],
  ["ConnectPlan", { reason: "mirrored in src/lib/tools/agentConnect.ts; covered by agentConnect.test.ts" }],
  ["PluginOutcome", { reason: "mirrored in src/lib/tools/agentConnect.ts; covered by agentConnect.test.ts" }],
  ["PluginPlan", { reason: "mirrored in src/lib/tools/agentConnect.ts; covered by agentConnect.test.ts" }],
  ["ConsoleContext", { reason: "Dock Console context read, mirrored in src/lib/terminal/consoleContext.ts; ConsoleScriptSuggestion.kind is a Rust string the TS side narrows to the ConsoleScriptKind union, which a field-for-field row reports as drift" }],
  ["DeadbranchBackupInfo", { reason: "deadbranch backup list; mirrored in src/lib/branches/types.ts" }],
  ["DeadbranchCleanResult", { reason: "deadbranch prune outcome; mirrored in src/lib/branches/types.ts" }],
  ["DeadbranchRestoreResult", { reason: "deadbranch restore outcome; mirrored in src/lib/branches/types.ts" }],
  ["DeadbranchScanResult", { reason: "deadbranch scan result; mirrored in src/lib/branches/types.ts" }],
  ["Graph", { reason: "MarkDev vault graph JSON; pending CONTRACTS row" }],
  ["InstallOutcome", { reason: "mirrored in src/lib/tools/externalTools.ts — pending CONTRACTS row" }],
  ["IpcError", { reason: "the command error payload; TypeScript reads it as the IpcError class in src/lib/ipc/invoke.ts, pinned per kind by src-tauri/src/ipc_error/wire_cases.json (Rust ipc_error tests and ipcError.test.ts) and by enum-variant-contract" }],
  ["LegacyHostReport", { reason: "carries the internally tagged enum LegacyStatus (`state`), which the struct checker does not model; read at the boundary by parseLegacyHosts in src/lib/terminal/legacySessions.ts, which validates every field and turns any state but `listed` into an unlisted host, pinned by legacySessions.test.ts and the Rust legacy tests" }],
  ["FileWriteError", { reason: "internally tagged enum (`code`) the struct checker does not model; mirrored in src/lib/files/types.ts and read by src/lib/files/fileWrite.ts, pinned by the Rust contract test file_write_error_serializes_to_the_contract_shape" }],
  ["KillOutcome", { reason: "unit enum (`killed` / `skipped_protected`), not a struct; the TypeScript union of the same name in src/lib/terminal/killOrigin.ts is held to its variants by enum-variant-contract.test.ts, and settleKill reads it by value, pinned by killOrigin.test.ts" }],
  ["LadderAssessment", { reason: "mirrored in src/lib/tools/externalTools.ts — pending CONTRACTS row" }],
  ["LiveRefreshOutcome", { reason: "devmap live refresh; pending CONTRACTS row" }],
  ["MaviAttachmentInfo", { reason: "camelCase wire struct (`rename_all`), which the struct checker refuses by design; mirrored in src/lib/mavi/types.ts and built field by field in src-tauri/src/mavi/wire.rs" }],
  ["MaviDiscoveredSessions", { reason: "camelCase wire struct (`rename_all`), which the struct checker refuses by design; mirrored in src/lib/mavi/types.ts" }],
  ["MaviSessionSearchHit", { reason: "camelCase wire struct (`rename_all`), which the struct checker refuses by design; mirrored in src/lib/mavi/types.ts" }],
  ["FeaturesView", { reason: "camelCase wire struct (`rename_all`), which the struct checker refuses by design; mirrored in src/lib/features/featureStore.ts and read field by field in adopt(), pinned by featureStore.test.ts and the Rust tool_config features_* tests" }],
  ["ManviStatus", { reason: "`manvi use --json` read-out; carries a serde(skip) typed selection and a nested selection union a field-for-field row cannot express" }],
  ["MergeQueuePlanReport", { reason: "declared in the vendored devmap-query crate (merge_queue.rs), not in src-tauri/src; the MergeQueuePlanReport in src/lib/workbench/attemptWorktree.ts is a deliberate subset that leaves out the freshness envelope, conflict_matrix and advisory_links the panel does not read, which a field-for-field row reports as drift" }],
  ["MergeTeardownError", { reason: "internally tagged enum (`code`) the struct checker does not model; mirrored in src/lib/branches/types.ts and read by src/lib/branches/mergeTeardown.ts, pinned by the Rust contract test the_result_and_every_error_serialize_to_the_contract_shape" }],
  ["PeerInboxPending", { reason: "the TS PeerInboxPending in src/lib/terminal/peerInbox.ts is the camelCase result of parsePeerInboxPending, which reads each snake_case key (wakes, auto_wake) and drops any wake that names no message, pinned by peerInbox.test.ts and the Rust desktop::peer_wake tests. A CONTRACTS row would report the renaming as drift." }],
  ["PreflightReport", { reason: "mirrored in src/lib/tools/externalTools.ts — pending CONTRACTS row" }],
  ["PreviewOutcome", { reason: "devmap preview batch; pending CONTRACTS row" }],
  ["ReliefOutcome", { reason: "internally tagged enum (`state`) the struct checker does not model; mirrored as ReliefOutcome in src/lib/health/hostRelief.ts and held to its variants by enum-variant-contract.test.ts, read by hostRelief.test.ts and the Rust wire-name test the_wire_names_are_the_contract" }],
  ["RepoMapLoad", { reason: "repo map panel load; pending CONTRACTS row" }],
  ["SearchHit", { reason: "MarkDev / vault search hit; pending CONTRACTS row" }],
  ["ReflinkResult", { reason: "worktree CoW clone result; mirrored in src/lib/branches/types.ts" }],
  [
    "Response",
    {
      reason:
        "tauri::ipc::Response raw binary frame (`GPBG` v1) returned by cmd_get_commit_graph; encoded by src-tauri/src/graph/binary.rs and decoded by decodeCommitGraphBinary in src/lib/graph/binaryGraph.ts, pinned field-for-field by src/lib/graph/__tests__/binaryGraph.parity.test.ts and CommitGraphPayload CONTRACTS",
    },
  ],
  ["SyntaxHighlightSpan", { reason: "syntax highlight IPC; pending CONTRACTS row" }],
  ["ToolConfigView", { reason: "mirrored in src/lib/tools/externalTools.ts — pending CONTRACTS row" }],
  ["ToolsStatus", { reason: "mirrored in src/lib/tools/externalTools.ts — pending CONTRACTS row" }],
  ["VerifyReport", { reason: "mirrored in src/lib/tools/externalTools.ts — pending CONTRACTS row" }],
  ["WorkspaceLinksResult", { reason: "workspace registry IPC; pending CONTRACTS row" }],
  ["WorkspaceSearchResult", { reason: "workspace registry IPC; pending CONTRACTS row" }],
  ["WorkspaceSnapshot", { reason: "workspace registry IPC; pending CONTRACTS row" }],
  ["WorktreeRouteInfo", { reason: "worktree route scanner result; mirrored in src/lib/branches/types.ts" }],
]);

/**
 * Every `.rs` file under a directory. A hand-rolled walk rather than a glob
 * library: fast-glob is only a transitive dependency here, and reaching past
 * package.json for it would break the day a parent stopped pulling it in.
 * @param dir absolute directory to walk
 */
function rustFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...rustFiles(full));
    else if (entry.isFile() && entry.name.endsWith(".rs")) out.push(full);
  }
  return out;
}

/**
 * Named types a source file's `#[tauri::command]` functions return. A command with no
 * return type contributes none: the match must stop at the signature's own `{`, not run on to
 * the next function in the file that happens to have an arrow.
 * @param source the text of one `.rs` file
 */
function returnedTypesOfSource(source: string): Map<string, string> {
  const found = new Map<string, string>();
  const commands = source.matchAll(
    /#\[tauri::command[^\]]*\][\s\S]{0,400}?fn\s+(\w+)\s*\([\s\S]*?\)\s*(?:->\s*([^{]+))?\{/g,
  );
  for (const command of commands) {
    for (const name of (command[2] ?? "").match(/\b[A-Z][A-Za-z0-9_]+\b/g) ?? []) {
      if (!NOT_PAYLOADS.has(name)) found.set(name, command[1]);
    }
  }
  return found;
}

/** Named types returned by every `#[tauri::command]` in the Rust tree. */
function ipcReturnedTypes(): Map<string, string> {
  const found = new Map<string, string>();
  for (const file of rustFiles(RUST_ROOT)) {
    for (const [name, command] of returnedTypesOfSource(readFileSync(file, "utf8"))) {
      found.set(name, command);
    }
  }
  return found;
}

describe("IPC type coverage is accounted for, not assumed", () => {
  const returned = ipcReturnedTypes();
  const covered = new Set<string>(CONTRACTS.flatMap((contract) => [...contract.structs]));

  it("gives a command with no return type no payload type", () => {
    // A void command used to be matched through to the next function with an arrow, so a test
    // helper returning PeerRecord looked like an IPC payload.
    const source = `
#[tauri::command(async)]
pub fn cmd_void(app: AppHandle, answer: Answer) {
    answer(&app);
}

#[cfg(test)]
mod tests {
    fn helper() -> crate::engine::agent_bus::PeerRecord {
        todo!()
    }
}

#[tauri::command]
pub async fn cmd_real(repo: String) -> Result<RealPayload, String> {
    Ok(RealPayload {})
}
`;
    expect([...returnedTypesOfSource(source).keys()]).toEqual(["RealPayload"]);
  });

  it("finds the commands to check at all", () => {
    // If the scan breaks, every other assertion here passes vacuously.
    expect(returned.size).toBeGreaterThan(30);
  });

  it("checks every IPC payload type except the ones listed with a reason", () => {
    const unchecked = [...returned.keys()].filter((name) => !covered.has(name)).sort();
    expect(unchecked).toEqual([...UNCHECKED.keys()].sort());
  });

  it("keeps the exemption list honest: nothing listed is secretly covered", () => {
    // An exemption that no longer applies should be deleted, not left to imply
    // the gap is bigger than it is.
    const stale = [...UNCHECKED.keys()].filter(
      (name) => covered.has(name) || !returned.has(name),
    );
    expect(stale, "these are no longer unchecked IPC types").toEqual([]);
  });

  it("gives every exemption a real reason", () => {
    for (const [name, { reason }] of UNCHECKED) {
      expect(reason.length, `${name} needs a reason, not a placeholder`).toBeGreaterThan(20);
    }
  });

  it("defers to the IPC orphan allowlist instead of restating it", () => {
    // These types are unchecked only because nothing calls the command that
    // returns them, and check-ipc-contract already owns that fact with a
    // justification per command. Wiring up a caller removes the allowlist
    // entry, and this fails — which is the prompt to add a type contract.
    for (const [name, { orphanCommand }] of UNCHECKED) {
      if (!orphanCommand) continue;
      expect(
        Object.keys(ORPHAN_ALLOWLIST),
        `${name} is exempt because ${orphanCommand} has no caller; if that changed, it needs a contract`,
      ).toContain(orphanCommand);
    }
  });
});
