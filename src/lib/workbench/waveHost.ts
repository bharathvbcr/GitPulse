// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The real effects behind a wave: Manvi's suggestions, the attempt launcher,
 * the verify gate, the worktree merge and the task store. Each is the seam the
 * rest of the app already uses; this file only adapts them to `WaveDeps`.
 */

import { get } from "svelte/store";
import { withDeadline } from "../async/deadline";
import { getCollisionRisk, getLaunchPreflight, planWaveBatch } from "../insights/client";
import type { CollisionRisk } from "../insights/types";
import { invoke } from "../ipc/invoke";
import { checkTasksReadiness } from "./readiness";
import { kindLabel, type RepoOperation } from "../repos/operation";
import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { loadTaskScopes } from "../tasks/scopes";
import type { TaskScope } from "../tasks/types";
import type { WorktreeInfo } from "../branches/types";
import {
  MAX_SUGGESTIONS, WorkbenchError, getRepository, getTask, getTaskRun, listTasks, newID, prepareTaskRun, putTask, request, suggestTasks, taskWrite, type SuggestParams, type TaskRun,
} from "./client";
import { mergeVerifiedAttempt, mergeVerifiedAttemptBatch } from "./attemptWorktree";
import { WORKTREE_PREPARE_TIMEOUT_MS, bounded } from "./taskActions";
import { checkoutCandidates, normalizeCheckout, preferredCheckout } from "./taskHandoff";
import { startPreparedAttempt } from "./taskTerminal";
import { getVerification, runVerification } from "./verification";
import { supportsManaged } from "./vocabulary";
import { createWavePersister, findActiveWave, type WaveTaskApi } from "./waveStore";
import { resumeWave, startWave, type CandidatePreflight, type Held, type HeldRead, type RunRead, type Suggestion, type WaveDeps, type WaveRunner } from "./waveLaunch";
import type { TaskSuggestions } from "./client";
import { describeError } from "../ui/copy/describeFailure";

/** `work.verify.task` can take minutes; a verdict still `running` after this is reported as such, never trusted. */
const VERIFY_WAIT_MS = 20 * 60_000;
const VERIFY_POLL_MS = 3_000;
/** The host's own bound on verifications in flight (`verification_driver.rs` `MAX_ACTIVE`); a wave keeps to it. */
export const HOST_VERIFY_LIMIT = 2;

/** What a wave asks Manvi to rank: the board's repository and the same priority filter as the Suggest next panel (absent: any priority). */
export function suggestParams(repositoryId: string, maxPriority?: number): SuggestParams {
  return { limit: MAX_SUGGESTIONS, repository_id: repositoryId, ...(maxPriority === undefined ? {} : { max_priority: maxPriority }) };
}

/** Starts a verification; with `base` the checkout is judged over that range (a re-verify after a merge). */
async function startVerification(taskId: string, base?: string): Promise<void> {
  if (!base) { await runVerification(taskId); return; }
  const raw = await request("verifications.run", { id: taskId, base });
  if (typeof raw !== "object" || raw === null) throw new WorkbenchError("protocol_error", "Task storage returned an invalid verification.");
}

export const taskApi: WaveTaskApi = {
  getTask,
  saveTask: (id, revision, draft) => putTask(taskWrite(id, revision, draft)),
  listCards: (status, cursor) => listTasks({ kind: "global" }, status, "", cursor, 100),
};

/** What a wave takes from a suggest answer: the ranking, and why it may not be a ranking of the whole board. */
export function readSuggestion(answer: TaskSuggestions): Suggestion {
  const reasons: string[] = [];
  if (!answer.board.complete) reasons.push(`the board was only partly read (${answer.board.scanned} tasks scanned)`);
  if (answer.board.unhydrated > 0) reasons.push(`${answer.board.unhydrated} open task${answer.board.unhydrated === 1 ? "'s" : "s'"} links were not read`);
  if (answer.excluded.unread > 0) reasons.push(`${answer.excluded.unread} task${answer.excluded.unread === 1 ? " was" : "s were"} left out unread`);
  const blocked = new Set(answer.blocked.map((entry) => entry.id));
  return {
    candidates: answer.suggestions.filter((entry) => !blocked.has(entry.id)).map((entry) => ({ id: entry.id, title: entry.title })),
    unread: reasons.length ? `${reasons.join("; ")}, so a blocker may be among what was not read.` : "",
    unchecked: answer.verification.unchecked,
  };
}

function readRun(run: TaskRun): RunRead {
  return { state: run.state, exitCode: run.exit_code, cwd: run.cwd, reason: run.reason };
}

/** The checkout a wave launches from: the repository's first open tab, else the folder beside its common dir. */
async function checkoutFor(repositoryId: string): Promise<string> {
  const repository = await getRepository(repositoryId);
  const tabs = get(repoStore).openTabs.map((tab) => ({ path: tab.path, label: tab.label }));
  const path = normalizeCheckout(preferredCheckout(checkoutCandidates(repositoryId, [repository], tabs, { caseInsensitive: isCaseInsensitiveFs() })));
  if (!path) throw new Error("No working checkout of this repository is open, so a wave has nowhere to start from.");
  return path;
}

/** Ends the wait, not the read, when the wave is stopped; reads that normally answer at once carry no deadline of their own. */
function stoppable<T>(work: Promise<T>, signal: AbortSignal): Promise<T> {
  return withDeadline(work, Infinity, { signal });
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const done = () => { clearTimeout(timer); signal.removeEventListener("abort", done); resolve(); };
    const timer = setTimeout(done, ms);
    signal.addEventListener("abort", done);
  });
}

/**
 * Claims the planner tells a person about. They hold nothing back, so a claim
 * store that could not be read, was read in part, or named a holder it could
 * not read is said in the answer and the batch still plans: refusing a wave
 * over an advisory sidecar would be a policy nobody asked for. The holder
 * wording is what `planBatch` puts after "claimed by".
 *
 * `unreadable` means no claim could be used, so none were checked. `partial`
 * means some were: the list was cut to its newest rows, the store was read with
 * lines skipped, or one claim named no holder. The two are not the same
 * sentence in the wave note.
 */
export function heldFromRisk(risk: Pick<CollisionRisk, "file_claims" | "claims_error" | "claims_truncated" | "claims_total">): HeldRead {
  const claims = risk.file_claims ?? [];
  const partial: string[] = [];
  const held: Held[] = [];
  for (const claim of claims) {
    const holder = claim.source === "declared" && claim.run_id
      ? `run ${claim.run_id}`
      : claim.source === "observed" && claim.session_id
        ? `session ${claim.session_id}`
        : "";
    if (!claim.path || !holder) {
      partial.push(`a claim on ${claim.path || "an unnamed path"} named no holder`);
      continue;
    }
    held.push({ path: claim.path, holder });
  }
  const error = (risk.claims_error ?? "").trim();
  if (error && held.length === 0) return { held, unreadable: [error, ...partial].join("; ") };
  if (error) partial.unshift(error);
  if (risk.claims_truncated) partial.unshift(`the notices cover the newest ${claims.length} of ${risk.claims_total ?? "more"} claims`);
  return partial.length ? { held, partial: partial.join("; ") } : { held };
}

export async function waveDeps(repositoryId: string, persist: WaveDeps["persist"], maxPriority?: number, overridePreflight = false): Promise<WaveDeps> {
  const checkout = await checkoutFor(repositoryId);
  let cachedScopes: Record<string, TaskScope> = Object.create(null);
  return {
    pollMs: 2_500,
    verifyLimit: HOST_VERIFY_LIMIT,
    now: () => Date.now(),
    id: newID,
    sleep,
    persist,
    suggest: async (signal) => readSuggestion(await bounded(suggestTasks(suggestParams(repositoryId, maxPriority)), undefined, undefined, signal)),
    scopes: async (ids, signal) => {
      const found = await stoppable(loadTaskScopes(invoke, checkout, ids), signal);
      cachedScopes = found;
      return new Map(Object.values(found).map((scope) => [scope.id, [...scope.planned_files, ...scope.agent_appended_files]]));
    },
    symbolScopes: async (ids, signal) => {
      const missing = ids.filter((id) => !(id in cachedScopes));
      const found = missing.length === 0 ? cachedScopes : await stoppable(loadTaskScopes(invoke, checkout, ids), signal);
      cachedScopes = found;
      return new Map(
        Object.values(found).map((scope) => [
          scope.id,
          [...(scope.planned_symbols ?? []), ...(scope.agent_appended_symbols ?? [])],
        ]),
      );
    },
    heldPaths: async (signal) => {
      try {
        return heldFromRisk(await stoppable(getCollisionRisk(checkout), signal));
      } catch (cause) {
        // A stop ends the wave; any other failure is claims not read, said in the note.
        if (signal.aborted) throw cause;
        return { held: [], unreadable: describeError(cause, "wave") };
      }
    },
    preflight: async (candidates, signal) => {
      const results = new Map<string, CandidatePreflight>();
      for (const candidate of candidates) {
        if (signal.aborted) throw new Error("The wave was stopped.");
        try {
          const verdict = await stoppable(getLaunchPreflight({
            repoPath: checkout,
            checkoutPath: checkout,
            candidateFiles: [...candidate.files],
            candidateSymbols: [...(candidate.symbols ?? [])],
            isolateWorktree: true,
            ...(candidate.files.length === 0 && candidate.title ? { promptText: candidate.title } : {}),
          }), signal);
          results.set(candidate.id, {
            blocked: verdict.blocked,
            reason: verdict.summary,
            ...(verdict.scope_source ? { scopeSource: verdict.scope_source } : {}),
            ...(verdict.degraded && !verdict.blocked ? { degraded: verdict.summary } : {}),
          });
        } catch (cause) {
          if (signal.aborted) throw cause;
          const detail = `preflight couldn't run (${describeError(cause, "wave")})`;
          results.set(candidate.id, {
            blocked: !overridePreflight,
            reason: overridePreflight ? "" : detail,
            ...(overridePreflight ? { degraded: detail } : {}),
          });
        }
      }
      return results;
    },
    planBatchGraph: async (candidates, maxBatchSize, signal) => {
      return stoppable(
        planWaveBatch({
          repoPath: checkout,
          maxBatchSize,
          candidates: candidates.map((c) => ({
            id: c.id,
            title: c.title,
            rank: c.rank,
            files: [...c.files],
            symbols: [...c.symbols],
          })),
        }),
        signal,
      );
    },
    readiness: async (ids, signal) => {
      try {
        return await stoppable(checkTasksReadiness(ids), signal);
      } catch (cause) {
        if (signal.aborted) throw cause;
        const error = describeError(cause, "wave");
        return new Map(ids.map((id) => [id, { ok: false as const, error }]));
      }
    },
    launch: async (taskId, ids, signal) => {
      // The provider the person last chose when it can be supervised, else Claude; never bypass, which is acknowledged afresh on every launch.
      const saved = get(interfaceStore).taskHandoff;
      const latest = await bounded(getTask(taskId), undefined, undefined, signal);
      const repository = await bounded(getRepository(repositoryId), undefined, undefined, signal);
      const run = await bounded(prepareTaskRun({
        kind: "managed", id: ids.runId, request_id: ids.requestId, task_id: latest.id, source_revision: latest.revision,
        repository_id: repository.id, repository_revision: repository.revision, repo_path: checkout, worktree: true,
        provider: supportsManaged(saved.provider) ? saved.provider : "claude",
        permission_mode: saved.permission === "bypass" ? "ask" : saved.permission, acknowledge_bypass: false,
        ...(overridePreflight ? { override_conflicts: true } : {}),
      }), WORKTREE_PREPARE_TIMEOUT_MS, undefined, signal);
      // Ends the wait on a stop; the run it was starting is left to its agent, like any started run.
      const started = await stoppable(startPreparedAttempt(run), signal);
      if (!started.ok) throw new Error(started.error);
      return readRun(started.run);
    },
    getRun: async (runId, signal) => {
      try { return readRun(await stoppable(getTaskRun(runId), signal)); }
      catch (cause) { if (cause instanceof WorkbenchError && cause.code === "not_found") return null; throw cause; }
    },
    verify: async (taskId, signal, post) => {
      await bounded(startVerification(taskId, post?.base), undefined, undefined, signal);
      const until = Date.now() + VERIFY_WAIT_MS;
      for (;;) {
        const verdict = await bounded(getVerification(taskId), undefined, undefined, signal);
        // After a merge the task's newest record may still be the earlier one: a verdict is waited for only once it is for the tip asked about.
        const settled = verdict.state !== "running" && (!post || verdict.record?.head === post.head);
        if (settled || Date.now() > until) return { state: verdict.state, stale: verdict.stale, head: verdict.record?.head || null };
        await sleep(VERIFY_POLL_MS, signal);
        if (signal.aborted) throw new Error("The wave was stopped while waiting for verification.");
      }
    },
    headOf: async (cwd, signal) => {
      const opts = { caseInsensitive: isCaseInsensitiveFs() };
      const key = identityKey(cwd, opts);
      // The head is all this reads, and the listing alone carries it.
      const own = (await stoppable(invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath: checkout, depth: "listing" }), signal)).find((entry) => identityKey(entry.path, opts) === key);
      if (!own) throw new Error(`${cwd} is no longer a worktree of the repository.`);
      return own.head;
    },
    merge: async ({ runId, cwd, head }) => {
      const taskId = (await getTaskRun(runId)).task_id;
      const merged = await mergeVerifiedAttempt({ id: runId, cwd, state: "exited", expires_at: 0 }, head, taskId || undefined);
      return { message: merged.message, beforeOid: merged.beforeOid, afterOid: merged.afterOid };
    },
    mergeBatch: async (targets) => {
      const lookups = await Promise.allSettled(
        targets.map(async (target) => ({
          target,
          taskId: (await getTaskRun(target.runId)).task_id,
        })),
      );
      const out: ({ ok: true; result: { message: string; beforeOid: string; afterOid: string | null } } | { ok: false; cause: unknown })[] =
        new Array(targets.length);
      const validIndices: number[] = [];
      const batchItems: { run: { id: string; cwd: string; state: "exited"; expires_at: number }; expectedHead: string; taskId?: string }[] = [];
      for (let i = 0; i < lookups.length; i += 1) {
        const lookup = lookups[i];
        if (lookup.status === "rejected") {
          out[i] = { ok: false, cause: lookup.reason };
          continue;
        }
        const { target, taskId } = lookup.value;
        validIndices.push(i);
        batchItems.push({
          run: { id: target.runId, cwd: target.cwd, state: "exited", expires_at: 0 },
          expectedHead: target.head,
          taskId: taskId || undefined,
        });
      }
      if (batchItems.length === 0) return out;
      const results = await mergeVerifiedAttemptBatch(batchItems);
      for (let j = 0; j < validIndices.length; j += 1) {
        const idx = validIndices[j];
        const res = results[j];
        out[idx] = res.ok
          ? { ok: true, result: { message: res.merged.message, beforeOid: res.merged.beforeOid, afterOid: res.merged.afterOid } }
          : { ok: false, cause: res.cause };
      }
      return out;
    },
    mainState: async (signal) => {
      // The count and the parked operation are the two things that make the main checkout not free to merge into.
      const listing = await stoppable(invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath: checkout, depth: "dirty" }), signal);
      const main = listing.find((entry) => entry.is_main);
      if (!main) throw new Error("The repository lists no main worktree.");
      const parked = await stoppable(invoke<RepoOperation | null>("cmd_repo_operation", { repoPath: main.path }), signal);
      return { dirty: main.dirty_files, operation: parked ? kindLabel(parked.kind) : null };
    },
  };
}

/** The one wave this window is running. A second never starts beside it: two would race for the same suggestions and checkouts. */
let current: WaveRunner | null = null;

export function currentWave(): WaveRunner | null {
  return current;
}

function adopt(runner: WaveRunner): WaveRunner {
  current = runner;
  return runner;
}

export async function beginWave(input: { repositoryId: string; n: number; waves: number; acceptUnchecked?: boolean; overridePreflight?: boolean; maxPriority?: number }): Promise<WaveRunner> {
  if (current?.record().state === "running") throw new Error("A wave is already running. Stop it before starting another.");
  const found = await findActiveWave(taskApi);
  if (found.record) throw new Error("A wave from before a restart is still marked running on the board. Resume or stop it before starting another.");
  if (!found.complete) throw new Error("The board couldn't be read far enough to be sure no other wave is running, so none was started.");
  return adopt(await startWave(input, await waveDeps(input.repositoryId, createWavePersister(taskApi), input.maxPriority, input.overridePreflight === true)));
}

/** Continues the wave a restart left running. `complete` false means some cards could not be read, so no wave found is not proof of none. */
export async function resumeActiveWave(): Promise<{ runner: WaveRunner | null; complete: boolean }> {
  if (current) return { runner: current, complete: true };
  const found = await findActiveWave(taskApi);
  if (!found.record) return { runner: null, complete: found.complete };
  const persist = createWavePersister(taskApi, found.record.members.map((m) => m.taskId));
  return { runner: adopt(await resumeWave(found.record, await waveDeps(found.record.repositoryId, persist, found.record.maxPriority, found.record.overridePreflight === true))), complete: found.complete };
}
