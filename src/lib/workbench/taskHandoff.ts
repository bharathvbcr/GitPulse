// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Handing a saved task to a coding agent.
 *
 * The launch itself still goes through `runs.prepare_*`; this module decides
 * what the form should already say when it opens, so the common case is one
 * button rather than four choices and a path typed from memory.
 *
 * ## The checkout
 *
 * A run needs a working checkout, and the panel used to start with that field
 * empty every single time — even though the application already knows the
 * answer twice over. A registered repository's `identity_key` is
 * `local:{git common dir}`, and the repository tabs the reader has open are
 * real working checkouts. `checkoutCandidates` offers both, labelled by where
 * each came from, because they are not equally trustworthy: an open tab is a
 * directory GitPulse opened and read, while the folder beside a common dir is
 * an inference that is wrong for a bare repository and for a linked worktree
 * whose main checkout has moved.
 *
 * ## Why bypass is never remembered
 *
 * Every other choice here is a convenience. `bypass` turns off the agent's
 * permission checks and its sandbox, and `sanitizeHandoff` deliberately
 * refuses to restore it: a mode that disables a safety control has to be
 * chosen deliberately, per launch, with the acknowledgement the panel asks
 * for. Remembering it would silently widen access on the next launch, which
 * is exactly the change a preference must not be able to make on its own.
 */

import type { LaunchPreflightVerdict } from "../insights/preflightTypes";
import { asAgentProvider, PERMISSION_MODES, PROVIDER_LABELS, supportsManaged, type AgentProvider, type PermissionMode, type RunKind } from "./vocabulary";
import { identityCommonDir, tabMatchesRegistered, type OpenTabRef, type RegisteredRef } from "./openMembership";
import { identityKey, normalizeRepoPath, type PathIdentityOptions } from "../repos/paths";
import { writable, type Readable } from "svelte/store";
import { describeFailure } from "../ui/copy/describeFailure";
import type { RunPreparation } from "./client";
import { HANDOFF_MODEL_CHOICES, MODEL_FIELDS, MODEL_FIELDS_BY_LAUNCHER, isEffortLevel, isModelId, type ModelChoice } from "../terminal/agentDefaults";

export type { AgentProvider };

export interface HandoffSettings {
  provider: AgentProvider;
  kind: RunKind;
  permission: PermissionMode;
  /** Opt-in multi-turn managed session parking (`max_continuations > 0`). */
  keepWarm?: boolean;
}

export interface CheckoutCandidate {
  path: string;
  label: string;
  /**
   * `open` — a repository tab GitPulse has open at this path.
   * `derived` — the folder beside the repository's git common directory.
   */
  source: "open" | "derived";
}

/** Longest checkout path accepted: the host's bound on a checkout path, in UTF-8 bytes (`terminal_launch::valid_path`). */
export const MAX_CHECKOUT_LENGTH = 4_096;

/**
 * What a profile with no remembered handoff starts from.
 *
 * Claude Code, because it is the agent this project is developed with and the
 * one its integration surfaces — plugin, hooks, notifications, managed adapter
 * — are exercised against. The connection stays terminal and the mode stays
 * `ask`: a first launch should be the reversible one, whichever provider runs
 * it, and the managed lane is a deliberate choice rather than a default.
 */
export function defaultHandoff(): HandoffSettings {
  return { provider: "claude", kind: "external_terminal", permission: "ask" };
}

export function isAgentProvider(value: unknown): value is AgentProvider {
  return asAgentProvider(value) !== null;
}

export function isRunKind(value: unknown): value is RunKind {
  return value === "external_terminal" || value === "managed";
}

/**
 * A remembered handoff, made safe to restore.
 *
 * Three rules, and each one closes a hole a plain `JSON.parse` would leave:
 * an unknown provider or mode falls back to the default; `bypass` is never
 * restored; and a managed run is only offered for a provider that has an
 * adapter, so a stored `{grok, managed}` cannot arrive at a launch button that
 * would fail.
 */
export function sanitizeHandoff(value: unknown): HandoffSettings {
  const base = defaultHandoff();
  if (!value || typeof value !== "object") return base;
  const raw = value as Partial<HandoffSettings>;
  const provider = isAgentProvider(raw.provider) ? raw.provider : base.provider;
  const kind = isRunKind(raw.kind) && supportsManaged(provider) ? raw.kind : "external_terminal";
  const permission = PERMISSION_MODES.includes(raw.permission as PermissionMode) && raw.permission !== "bypass"
    ? (raw.permission as PermissionMode)
    : base.permission;
  return {
    provider,
    kind,
    permission,
    ...(kind === "managed" && raw.keepWarm === true ? { keepWarm: true } : {}),
  };
}

/**
 * Providers with a managed connection. Grok and Antigravity are terminal-only.
 *
 * Re-exported, not redefined: the list belongs to `vocabulary.ts`, which the
 * wire-response guards can also reach. Handoff callers keep importing it from
 * here.
 */
export { MANAGED_PROVIDERS, supportsManaged } from "./vocabulary";

/**
 * The handoff a menu choice starts from.
 *
 * The context menu offers a provider and a connection; the permission mode
 * carries over from the last launch, because that is the choice a reader
 * makes once and the one they would be annoyed to re-make. `reconcileHandoff`
 * then drops an impossible pair rather than letting it reach a launch button.
 */
export function handoffFromTarget(
  target: { provider: AgentProvider; kind: RunKind },
  remembered: HandoffSettings,
): HandoffSettings {
  return reconcileHandoff({
    provider: target.provider,
    kind: target.kind,
    permission: remembered.permission,
    ...(remembered.keepWarm === true ? { keepWarm: true } : {}),
  });
}

/** Keeps a settings object coherent after one field changes. */
export function reconcileHandoff(settings: HandoffSettings): HandoffSettings {
  const kind = supportsManaged(settings.provider) ? settings.kind : "external_terminal";
  const { keepWarm, ...rest } = settings;
  return {
    ...rest,
    kind,
    ...(kind === "managed" && keepWarm === true ? { keepWarm: true } : {}),
  };
}

export { PROVIDER_LABELS };

/** Display order on the handoff control. Claude Code first because it is the default. */
export const PROVIDER_CHOICES: readonly AgentProvider[] = ["claude", "codex", "grok", "agy"];

export function describeHandoff(settings: HandoffSettings): string {
  const connection = settings.kind === "managed" ? "managed" : "terminal";
  return `${PROVIDER_LABELS[settings.provider]} · ${connection}`;
}

/**
 * A typed or stored checkout path, trimmed and bounded, or "".
 *
 * Validity is delegated to `normalizeRepoPath`, which already owns what
 * counts as a usable path (control characters, empty, bare separators) — but
 * the *original* trimmed text is what is returned and sent onward. The
 * normalizer rewrites `\` to `/` and collapses separators, which is right for
 * comparing two paths and wrong for handing one to a shell on Windows.
 */
export function normalizeCheckout(value: unknown): string {
  if (typeof value !== "string") return "";
  const text = value.trim();
  if (!text || !ABSOLUTE_PATH.test(text) || UTF8.encode(text).length > MAX_CHECKOUT_LENGTH) return "";
  return normalizeRepoPath(text) ? text : "";
}

/**
 * The absolute spellings the host can accept: POSIX `/…`, a Windows drive
 * `C:\…` or `C:/…`, or a UNC `\\server\…`. The host's `Path::is_absolute`
 * has the last word for its own platform; this only refuses what no
 * platform takes, so a relative path is caught before Launch, not after.
 */
const ABSOLUTE_PATH = /^(?:\/|[A-Za-z]:[\\/]|\\\\[^\\])/;
const UTF8 = new TextEncoder();

/**
 * The working checkouts this repository could be launched in, best first.
 *
 * Open tabs come first and in the order the reader opened them, because
 * those are directories the application has actually resolved. The folder
 * beside the git common directory is appended only when nothing already
 * covers it, and is marked `derived` so the panel can say where it came from
 * rather than presenting a guess as a fact.
 */
export function checkoutCandidates(
  repositoryId: string,
  repositories: readonly RegisteredRef[],
  openTabs: readonly OpenTabRef[],
  options: PathIdentityOptions,
): CheckoutCandidate[] {
  const repository = repositories.find((entry) => entry.id === repositoryId);
  if (!repository) return [];
  const out: CheckoutCandidate[] = [];
  const seen = new Set<string>();
  // `identityKey`, not `normalizeRepoPath`: the latter normalizes separators
  // but not case, so on a case-insensitive filesystem `/work/GitPulse` and
  // `/WORK/gitpulse` are one checkout offered twice. `options` carries which
  // rule this host follows, and this is the only place that must obey it.
  for (const tab of openTabs) {
    const path = normalizeCheckout(tab.path);
    if (!path || !tabMatchesRegistered(path, repository.identity_key, options)) continue;
    const key = identityKey(path, options);
    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push({ path, label: tab.label || path, source: "open" });
  }
  const common = identityCommonDir(repository.identity_key);
  const derived = common ? checkoutBesideCommonDir(common) : null;
  if (derived) {
    const key = identityKey(derived, options);
    if (key && !seen.has(key)) out.push({ path: derived, label: derived, source: "derived" });
  }
  return out;
}

/**
 * `/work/repo/.git` -> `/work/repo`.
 *
 * Returns null for anything that is not a `.git` directory, which is exactly
 * the bare-repository case: there the common dir *is* the repository and
 * there is no working tree to hand an agent.
 */
export function checkoutBesideCommonDir(common: string): string | null {
  const normalized = normalizeCheckout(common);
  if (!normalized) return null;
  const trimmed = normalized.replace(/[\\/]+$/, "");
  const match = /^(.*)[\\/]\.git$/.exec(trimmed);
  const parent = match?.[1];
  return parent ? parent : null;
}

export function preferredCheckout(candidates: readonly CheckoutCandidate[]): string {
  return candidates[0]?.path ?? "";
}

export interface HandoffPreflightState {
  status: "idle" | "checking" | "ready" | "error";
  verdict: LaunchPreflightVerdict | null;
  error?: string;
}

export interface HandoffGate {
  ok: boolean;
  /** Why the launch button is disabled, in one sentence, or "" when it is not. */
  reason: string;
}

/**
 * Whether this handoff can be launched, and if not, the one thing to fix.
 *
 * Ordered by what the reader should do first, so the message changes as they
 * fill the form instead of naming the last problem alphabetically.
 */
export function handoffGate(input: {
  checkout: string;
  settings: HandoffSettings;
  acknowledgedBypass: boolean;
  dirty: boolean;
  busy: boolean;
  /** What the reader typed for this launch's model; absent or blank keeps the saved default. */
  model?: ModelOverride;
  /** Live 3-layer preflight conflict check for this checkout and task scope. */
  preflight?: HandoffPreflightState;
  /** Explicit confirmation from the person to launch despite preflight conflicts. */
  overrideConflicts?: boolean;
}): HandoffGate {
  if (input.busy) return { ok: false, reason: "A launch is already in progress." };
  if (input.dirty) return { ok: false, reason: "Save your task edits before running an agent." };
  if (!normalizeCheckout(input.checkout)) {
    return { ok: false, reason: "Choose the working checkout this agent should run in." };
  }
  if (input.settings.kind === "managed" && !supportsManaged(input.settings.provider)) {
    return { ok: false, reason: `${PROVIDER_LABELS[input.settings.provider]} supports terminal handoffs only.` };
  }
  if (input.settings.permission === "bypass" && !input.acknowledgedBypass) {
    return { ok: false, reason: "Bypass needs an explicit authorization for this run." };
  }
  if (input.model) {
    const override = launchModelOverride(input.settings, input.model);
    if (!override.ok) return { ok: false, reason: override.reason };
  }
  if (input.preflight?.status === "checking" && !input.overrideConflicts) {
    return {
      ok: false,
      reason: "Checking for preflight conflicts before launch…",
    };
  }
  if (input.preflight?.status === "error" && !input.overrideConflicts) {
    const detail = input.preflight.error?.trim();
    return {
      ok: false,
      reason: detail
        ? `Preflight conflict check failed (${detail}). Confirm override to launch anyway.`
        : "Preflight conflict check failed. Confirm override to launch anyway.",
    };
  }
  if (input.preflight?.verdict?.blocked && !input.overrideConflicts) {
    return {
      ok: false,
      reason: input.preflight.verdict.summary || "Resolve preflight conflicts or confirm override before launching.",
    };
  }
  return { ok: true, reason: "" };
}

/**
 * A run's recorded model, as one line: `opus · high effort · advisor fable`.
 * Fields this does not name are shown as `field value`, so a field added
 * later is still visible rather than dropped.
 */
export function modelChoiceLabel(choice: Readonly<Record<string, string>>): string {
  // The record's key order is the JSON object's (alphabetical from the host),
  // so it is put in the order a settings row shows them.
  const rank = (field: string) => { const at = (MODEL_FIELDS as readonly string[]).indexOf(field); return at < 0 ? MODEL_FIELDS.length : at; };
  return Object.entries(choice)
    .sort(([a], [b]) => rank(a) - rank(b))
    .map(([field, value]) => field === "model" ? value : field === "effort" ? `${value} effort` : `${field} ${value}`)
    .join(" · ");
}

/** The model fields a reader may set for one launch; "" keeps the saved default's. */
export interface ModelOverride { model: string; effort: string; advisor: string }
export const NO_MODEL_OVERRIDE: ModelOverride = { model: "", effort: "", advisor: "" };

/** Which of {@link ModelOverride}'s fields this provider's launcher takes. */
export function modelOverrideFields(provider: AgentProvider): (keyof ModelOverride)[] {
  const fields = MODEL_FIELDS_BY_LAUNCHER[provider] ?? [];
  return (["model", "effort", "advisor"] as const).filter((field) => fields.includes(field));
}

/**
 * The names this provider's `field` offers as a choice, or `null` when the
 * field stays free text. "" (the saved default) is always offered beside them.
 */
export function modelOverrideChoices(provider: AgentProvider, field: "model" | "advisor"): readonly string[] | null {
  return HANDOFF_MODEL_CHOICES[provider]?.[field] ?? null;
}

/**
 * This launch's model fields, to send as `model_choice` — `undefined` when
 * none is set, so the saved default applies untouched.
 *
 * The host overlays these on the saved default field by field and records the
 * result on the attempt. A field this provider's launcher does not take is
 * not sent. One that is not a valid value is refused here, by name, rather
 * than dropped: a launch that quietly ignored what the reader typed would run
 * a model they did not choose. A managed attempt takes none, because Manvi
 * sets its model and the host refuses an override it would not apply.
 */
export function launchModelOverride(
  settings: Pick<HandoffSettings, "provider" | "kind">,
  input: ModelOverride,
): { ok: true; choice: ModelChoice | undefined } | { ok: false; reason: string } {
  const typed: Partial<ModelOverride> = {};
  for (const field of modelOverrideFields(settings.provider)) {
    const value = input[field].trim();
    if (value) typed[field] = value;
  }
  if (!Object.keys(typed).length) return { ok: true, choice: undefined };
  if (settings.kind === "managed") {
    return { ok: false, reason: "A managed agent uses Manvi's model. Clear this launch's model, or start it in a terminal." };
  }
  const choice: ModelChoice = {};
  if (typed.model !== undefined) {
    if (!isModelId(typed.model)) return { ok: false, reason: `“${typed.model}” is not a model name.` };
    choice.model = typed.model;
  }
  if (typed.effort !== undefined) {
    if (!isEffortLevel(typed.effort)) return { ok: false, reason: `“${typed.effort}” is not an effort level.` };
    choice.effort = typed.effort;
  }
  if (typed.advisor !== undefined) {
    if (!isModelId(typed.advisor)) return { ok: false, reason: `“${typed.advisor}” is not an advisor model name.` };
    choice.advisor = typed.advisor;
  }
  return { ok: true, choice };
}

/**
 * Preparations whose outcome is unknown, one per task, kept outside any form.
 *
 * A lost reply leaves a request the store may already have committed, and
 * only replaying it exactly — same `id`, same `request_id` — can settle that
 * without risking a second run. Held in a form, it died with the form: the
 * board sheet closed or the task tab switched, and the next press minted a
 * new identity. Held here, any form for the task replays it, until the store
 * answers or the reader discards it deliberately.
 */
const pendingPreparations = new Map<string, RunPreparation>();
/** Far above the tasks one person launches at once; the oldest goes first. */
export const MAX_PENDING_PREPARATIONS = 64;
const pendingRevision = writable(0);
/**
 * Changes whenever a preparation is held or released. A form that restored a
 * held copy is not the form the store answers: when the pane remounts mid-call
 * the answer reaches the form that sent it, which is gone, and releases the
 * hold there. Watching this is how the restored copy learns it was settled.
 */
export const pendingPreparationsChanged: Readable<number> = { subscribe: pendingRevision.subscribe };

/** The unknown-outcome preparation held for `taskId`, as a copy, or null. */
export function pendingPreparationFor(taskId: string): RunPreparation | null {
  const held = pendingPreparations.get(taskId);
  return held ? structuredClone(held) : null;
}

/** Holds `preparation` for its task until the store answers it. */
export function holdPendingPreparation(preparation: RunPreparation): void {
  pendingPreparations.delete(preparation.task_id);
  pendingPreparations.set(preparation.task_id, structuredClone(preparation));
  while (pendingPreparations.size > MAX_PENDING_PREPARATIONS) {
    const oldest = pendingPreparations.keys().next();
    if (oldest.done) break;
    pendingPreparations.delete(oldest.value);
  }
  pendingRevision.update((n) => n + 1);
}

/**
 * Stops holding `taskId`'s preparation — only the one named `id` when given,
 * so a form settling an older attempt cannot drop a newer one.
 */
export function releasePendingPreparation(taskId: string, id?: string): void {
  if (id !== undefined && pendingPreparations.get(taskId)?.id !== id) return;
  if (pendingPreparations.delete(taskId)) pendingRevision.update((n) => n + 1);
}

/** Short, non-repeating state word for a run row. */
/**
 * A prepared attempt past its expiry.
 *
 * The store stops counting such a row against the repository at exactly this
 * moment — its "is this repository busy" predicate is
 * `state IN ('starting','running','unresolved') OR (state='prepared' AND
 * expires_at > now)` — and it refuses every transition out of it but `cancel`.
 * So it is history that still says "Prepared", and telling the two apart is
 * the difference between a run the reader can act on and a phantom the panel
 * long ago stopped polling.
 *
 * `now` is a parameter so the caller can pass one instant to a whole render
 * pass, rather than each call reading a slightly different clock.
 */
export function runExpired(run: { state: string; expires_at: number }, now: number = Date.now()): boolean {
  if (run.state !== "prepared") return false;
  // Negated rather than written as `<=`, so an unreadable expiry — NaN, a
  // missing field, a string the wire should never have carried — lands on
  // *expired*. Every NaN comparison is false, so `<= now` called such a row
  // live forever: the panel would keep polling something that can never
  // change and keep offering a recover button the store always refuses. This
  // is also exactly the complement of the store's own "still holds the
  // repository" test (`expires_at > now`), and the two must not drift apart:
  // the panel calling a row live while the store has already released it is
  // the phantom "Prepared" attempt this predicate exists to end.
  return !(Number(run.expires_at) * 1000 > now);
}

/** States in which an attempt holds its checkout whatever the clock says. */
export const HOLDING_STATES: readonly string[] = ["starting", "running", "unresolved"];

/**
 * Whether the store still counts this attempt against its checkout.
 *
 * The exact mirror of the store's predicate — `state IN ('starting','running',
 * 'unresolved') OR (state='prepared' AND expires_at > now)`. The panel used to
 * call only prepared/starting/running "live", so an `unresolved` attempt — the
 * one that blocks a launch and needs action — rendered as finished history,
 * and the form opened as if a launch could succeed.
 */
export function runHoldsCheckout(run: { state: string; expires_at: number }, now: number = Date.now()): boolean {
  if (HOLDING_STATES.includes(run.state)) return true;
  return run.state === "prepared" && !runExpired(run, now);
}

/**
 * The attempt already holding `checkout`, if any.
 *
 * One checkout holds one agent, so a second task aimed at a busy checkout can
 * only run in a worktree of its own. Knowing that before pressing launch is
 * what turns "already has a prepared, active or unresolved run" into a launch
 * that just works. Compared by Git directory when both sides know it — the
 * key the store itself refuses on — and otherwise by the directory, each by
 * path identity, so `/work/Repo` and `/work/repo` on a case-insensitive disk
 * are one.
 */
export function attemptHolding<T extends { state: string; expires_at: number; cwd: string; git_dir?: string }>(
  runs: readonly T[],
  target: CheckoutTarget,
  options: PathIdentityOptions,
  now: number = Date.now(),
): T | null {
  const key = identityKey(normalizeCheckout(target.path), options);
  if (!key) return null;
  const gitKey = target.git_dir ? identityKey(target.git_dir, options) : "";
  return runs.find((run) => {
    if (!runHoldsCheckout(run, now)) return false;
    // The store's key where both sides have it: an attempt in a subfolder
    // holds the checkout, one in a worktree nested inside it does not.
    if (gitKey && run.git_dir) return identityKey(run.git_dir, options) === gitKey;
    return identityKey(run.cwd, options) === key;
  }) ?? null;
}

/**
 * Whether anyone holds the checkout, as far as it could be read.
 *
 * `unknown` is the read that has not answered yet or failed. It must be
 * treated as held: calling it "nobody holds this" let a second agent launch
 * into a checkout that already had one. `reads` is the list of holding runs
 * as read, or null while it is not known.
 */
export type CheckoutHolder<T> =
  | { kind: "free" }
  | { kind: "held"; run: T }
  | { kind: "unknown"; reason: string };

export function checkoutHolder<T extends { state: string; expires_at: number; cwd: string; git_dir?: string }>(
  reads: readonly T[] | null,
  readError: string | null,
  target: CheckoutTarget,
  options: PathIdentityOptions,
  now: number = Date.now(),
): CheckoutHolder<T> {
  if (reads === null) {
    return { kind: "unknown", reason: readError ? `reading the checkout's agents failed (${readError})` : "still reading the checkout's agents" };
  }
  const run = attemptHolding(reads, target, options, now);
  return run ? { kind: "held", run } : { kind: "free" };
}

/**
 * A checkout as `attemptHolding` asks about it: the chosen path, and its Git
 * directory once the host has said (`checkoutIdentity`); null or absent while
 * unknown, when the comparison falls back to the directory itself.
 */
export interface CheckoutTarget { path: string; git_dir?: string | null }

/**
 * Whether "Release" applies: the attempt holds its checkout and only the host
 * can say whether its owner and process are gone. The host decides; this only
 * decides whether to ask.
 */
export function canRelease(run: { state: string }): boolean {
  return HOLDING_STATES.includes(run.state);
}

/**
 * The one word a run row leads with.
 *
 * `exited` covers two different facts. An observed exit has an exit code; a
 * reconciled attempt ended in a way nobody observed (`outcome_uncertain`), and
 * reading it as "Process exited" would claim an observation that never
 * happened.
 */
export function runStatusLabel(
  run: { state: string; expires_at: number; outcome_uncertain: boolean },
  now: number = Date.now(),
): string {
  if (run.state === "exited") return run.outcome_uncertain ? "Ended — outcome unknown" : "Process exited";
  if (runExpired(run, now)) return "Preparation expired";
  return runStateLabel(run.state);
}

/**
 * What a run whose process never started is called: the house headline
 * ("Couldn't start the run.") without its stop, because it fills a status chip
 * whose siblings are "Running" and "Exited". The reason is shown beside it.
 */
export const RUN_START_FAILED_LABEL: string = describeFailure({ verb: "start", object: "the run" }, "").headline.replace(/\.$/, "");

export function runStateLabel(state: string): string {
  switch (state) {
    case "prepared": return "Prepared";
    case "starting": return "Starting";
    case "running": return "Running";
    case "exited": return "Exited";
    case "failed": return RUN_START_FAILED_LABEL;
    case "cancelled": return "Canceled";
    case "unresolved": return "Unresolved";
    default: return state;
  }
}
