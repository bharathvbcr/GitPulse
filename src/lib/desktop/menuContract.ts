// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { MenuAgentRequest, MenuLabel, MenuState } from "./menuState";
import { REGISTERED_VIEWS } from "../views/viewRegistry";
import { readIpcError } from "../ipc/invoke";

/**
 * The frontend half of the native-menu payload contract.
 *
 * `MenuState::validate` in `src-tauri/src/desktop/state.rs` rejects a
 * presentation that breaks any rule below, and a rejection is not a partial
 * update: `cmd_set_menu_state` returns before it touches the menu, so the menu
 * bar, the tray and the status popover all keep whatever they last accepted.
 * One malformed payload therefore freezes every native surface on stale data
 * until some later state happens to pass — which is exactly what the
 * `desktop:menu-state` diagnostic reports, and why the app looked wedged
 * rather than merely wrong.
 *
 * Nothing on this side enforced the rules. `buildMenuState` is now total: it
 * clamps, dedupes and drops so that every payload it returns satisfies the
 * validator by construction. `menuStateProblem` returns the message Rust would,
 * so the suites can prove that against hostile input instead of trusting it,
 * and `sendableMenuState` applies the same check once more at the IPC boundary
 * — because "total" is a property of today's code, and the cost of it lapsing
 * is a permanently inert menu rather than one wrong row.
 *
 * `scripts/menu-state-contract.test.ts` reads state.rs and actions.rs and
 * asserts this mirror agrees with them on every limit, every enum and the full
 * action vocabulary, so the two cannot drift apart silently.
 */

/** Rust measures `String::len()` in bytes; `String.length` counts UTF-16 units. */
const ENCODER = new TextEncoder();
export function byteLength(text: string): number {
  return ENCODER.encode(text).length;
}

/** Every ceiling state.rs enforces, in the units it enforces them in. */
export const MENU_LIMITS = {
  /** Maximum `enabled` entries. */
  enabled: 128,
  /** Maximum `checked` entries. */
  checked: 64,
  /** Maximum `labels` entries. */
  labels: 64,
  /** Maximum switcher rows. */
  repositories: 64,
  /** Maximum `trayDetails` rows. */
  trayDetails: 16,
  /** Maximum bytes for any single presentation string. */
  text: 2048,
  /** Maximum bytes for a repository path. */
  path: 16384,
  /** Maximum code points in the tray title. */
  trayTitleChars: 24,
  /** Maximum value of a switcher row's changed/conflicts badge. */
  count: 1_000_000,
  /**
   * Maximum agents reported as waiting on the reader (`MAX_AGENTS_WAITING`).
   * Far above the sessions that can be open at once; a figure past it is a
   * defect upstream, and the tray only ever says whether and roughly how many.
   */
  agentsWaiting: 999,
  /** Maximum surfaced `agentRequests` entries (`MAX_MENU_AGENT_REQUESTS`). */
  agentRequests: 8,
  /** Maximum UTF-8 bytes for an agent request id (`MAX_AGENT_REQUEST_ID_BYTES`). */
  agentRequestIdBytes: 256,
  /** Maximum native menu accelerator overrides (`accelerators.len() > 64`). */
  accelerators: 64,
} as const;

export const MENU_TONES = ["neutral", "warning", "busy", "changed", "clean"] as const;
export const MENU_WATCH_STATUSES = ["unknown", "watching", "degraded"] as const;
export const MENU_AGENT_SOURCES = ["terminal", "managed", "inbox", "external"] as const;
export const MENU_AGENT_PROVIDERS = ["claude", "agy", "codex", "manvi", "grok", "shell", "other"] as const;
export const MENU_AGENT_URGENCIES = ["blocking", "error", "informational"] as const;
/** The only actions the tray summary row may invoke. */
export const TRAY_SUMMARY_IDS = [
  "open",
  "refresh",
  "section:work:overview",
  "section:history:graph",
] as const;

export const REPOSITORY_PREFIX = "activate-repo:";
export const RECENT_PREFIX = "open-recent:";
export const FOCUS_AGENT_PREFIX = "focus-agent:";

/**
 * Every id `NativeAction::parse` resolves to an action that carries no path.
 *
 * Path-carrying ids (`activate-repo:…`, `open-recent:…`) are deliberately
 * absent: state.rs accepts them nowhere in `enabled`, `checked` or `labels`,
 * because those lists are matched by exact id and a path is not a constant.
 */
export const MENU_ACTION_IDS: readonly string[] = [
  "clear-recents", "check-updates", "stage-all", "unstage-all", "create-branch",
  "rename-branch", "operation-continue", "operation-abort", "operation-skip",
  "copy-repo-path", "copy-branch", "copy-commit", "reveal-repo", "open-remote",
  "open", "clone", "settings", "shortcuts", "diagnostics", "documentation",
  "release-notes", "report-issue", "setup-tools", "safe-mode", "walkthrough", "permissions",
  "zoom-in", "zoom-out",
  "reset-zoom", "refresh", "toggle-theme", "theme-system", "theme-light",
  "theme-dark", "tab-work", "tab-history", "tab-code", "tab-insights", "tab-mavi", "fleet", "agents",
  "terminal-dock", "fetch", "pull", "push", "stash", "stash-pop",
  "quick-commit", "undo-op", "redo-op", "rebase", "palette", "focus-filter", "close-tab",
  "next-repo-tab", "prev-repo-tab", "reopen-repo-tab",
  "repo-tab-1", "repo-tab-2", "repo-tab-3", "repo-tab-4", "repo-tab-5", "repo-tab-6",
  "repo-tab-7", "repo-tab-8", "repo-tab-9",
];

/**
 * The jump-to-repository-tab ids in digit order: `REPO_TAB_JUMP_IDS[n - 1]` is
 * the item bound to ⌘n, and the ninth selects the LAST tab. Mirrors
 * `actions::REPO_TAB_IDS`; both are entries of `MENU_ACTION_IDS`, which the
 * contract test holds to `NativeAction::parse`.
 */
export const REPO_TAB_JUMP_IDS: readonly string[] = MENU_ACTION_IDS.filter((id) =>
  /^repo-tab-[1-9]$/.test(id),
);

/**
 * Section destinations, taken from the registry rather than spelled again.
 *
 * `scripts/view-menu-contract.test.ts` already proves the registry and
 * `actions::SECTION_MENUS` list the same sixteen destinations, so deriving
 * them here inherits that guarantee instead of opening a third place to drift.
 */
export const MENU_SECTION_IDS: readonly string[] = REGISTERED_VIEWS.flatMap((view) =>
  (view.sections ?? []).map((section) => `section:${view.id}:${section.id}`),
);

/** Mirrors the `known` closure in `MenuState::validate`. */
export function isKnownAction(id: string): boolean {
  if (id.startsWith("section:")) return MENU_SECTION_IDS.includes(id);
  return MENU_ACTION_IDS.includes(id);
}

/** Mirrors `state::checkable`. */
export function isCheckable(id: string): boolean {
  return (
    id.startsWith("tab-") ||
    id.startsWith("section:") ||
    id.startsWith(REPOSITORY_PREFIX) ||
    ["theme-system", "theme-light", "theme-dark", "fleet", "agents", "terminal-dock"].includes(id)
  );
}

/** Mirrors `state::UNKNOWN_ACTION_ERROR`: the refusal prefix before `": "` and the refused id. */
export const UNKNOWN_ACTION_ERROR = "Native menu state contains an unknown action";
/** Mirrors `state::REFUSED_ID_MAX_CHARS`, in code points as Rust counts `chars()`. */
export const REFUSED_ID_MAX_CHARS = 128;

/** Mirrors `state::refused_id_display`: bounded, with control characters (Cc) replaced. */
export function refusedIdDisplay(id: string): string {
  return Array.from(id)
    .slice(0, REFUSED_ID_MAX_CHARS)
    .map((char) => (/\p{Cc}/u.test(char) ? "\uFFFD" : char))
    .join("");
}

/**
 * The id a `menu_action_refused` rejection carries in `detail.id`, or null for
 * any other failure. Read by kind, never from the message: the message is for
 * a person (`readIpcError`).
 */
export function refusedActionId(error: unknown): string | null {
  const refusal = readIpcError(error);
  if (refusal?.kind !== "menu_action_refused") return null;
  const id = (refusal.detail as { id?: unknown } | null | undefined)?.id;
  return typeof id === "string" ? id : null;
}

/**
 * `state` without the ids the native side refused: dropped from `enabled`,
 * `checked`, `labels` and `accelerators`, and a refused tray summary falls
 * back to "open". Every removal disables or unlabels an item, never enables
 * one, so a drifted id costs that entry and not the whole menu.
 */
export function withoutRefusedActions(state: MenuState, refused: ReadonlySet<string>): MenuState {
  if (refused.size === 0) return state;
  const keep = (id: string) => !refused.has(id);
  return {
    ...state,
    enabled: state.enabled.filter(keep),
    checked: state.checked.filter(keep),
    labels: state.labels.filter((label) => keep(label.id)),
    ...(state.accelerators && {
      accelerators: Object.fromEntries(
        Object.entries(state.accelerators).filter(([id]) => keep(id)),
      ),
    }),
    traySummary: keep(state.traySummary.id)
      ? state.traySummary
      : { ...state.traySummary, id: "open" },
  };
}

/**
 * The message `MenuState::validate` would return for this payload, or null
 * when it would accept it. Branch order matches the Rust function so a
 * failure here points at the same check.
 */
export function menuStateProblem(state: MenuState): string | null {
  const card = state.status;
  const over = (text: string) => byteLength(text) > MENU_LIMITS.text;
  if (
    !(MENU_TONES as readonly string[]).includes(card.tone) ||
    !(MENU_WATCH_STATUSES as readonly string[]).includes(card.watchStatus) ||
    [card.repository, card.branch, card.headline, card.primaryLabel].some(over) ||
    [card.upstream, card.operation, card.activity].some((text) => text !== null && over(text))
  ) {
    return "Invalid status card presentation";
  }
  if (
    state.enabled.length > MENU_LIMITS.enabled ||
    state.checked.length > MENU_LIMITS.checked ||
    state.labels.length > MENU_LIMITS.labels ||
    state.repositories.length > MENU_LIMITS.repositories ||
    !Number.isInteger(state.repositoriesHidden) ||
    state.repositoriesHidden < 0 ||
    state.repositoriesHidden > MENU_LIMITS.count ||
    (state.repositoriesHidden > 0 && state.repositories.length < MENU_LIMITS.repositories) ||
    state.agentRequests.length > MENU_LIMITS.agentRequests ||
    !Number.isInteger(state.agentRequestsHidden) ||
    state.agentRequestsHidden < 0 ||
    state.agentRequestsHidden > MENU_LIMITS.agentsWaiting ||
    (state.agentRequestsHidden > 0 && state.agentRequests.length < MENU_LIMITS.agentRequests)
  ) {
    return "Native menu state exceeds its entry limit";
  }
  const unknown =
    state.enabled.find((id) => !isKnownAction(id)) ??
    state.checked.find((id) => !isKnownAction(id) || !isCheckable(id)) ??
    ((TRAY_SUMMARY_IDS as readonly string[]).includes(state.traySummary.id)
      ? undefined
      : state.traySummary.id) ??
    state.labels.find((label) => !isKnownAction(label.id))?.id ??
    // Rust keeps these in a BTreeMap, so it meets them in sorted order.
    Object.keys(state.accelerators ?? {}).sort().find((id) => !isKnownAction(id));
  if (unknown !== undefined) {
    return `${UNKNOWN_ACTION_ERROR}: ${refusedIdDisplay(unknown)}`;
  }
  const labelIds = new Set<string>();
  for (const label of state.labels) {
    if (over(label.text) || labelIds.has(label.id)) {
      return "Native menu state contains an invalid label";
    }
    labelIds.add(label.id);
  }
  const paths = new Set<string>();
  for (const repo of state.repositories) {
    if (
      !repo.path ||
      byteLength(repo.path) > MENU_LIMITS.path ||
      over(repo.label) ||
      paths.has(repo.path)
    ) {
      return "Native menu state contains an invalid repository";
    }
    paths.add(repo.path);
    if (repo.active !== (state.activePath === repo.path)) {
      return "Native menu active repository does not match its path";
    }
    if (
      (repo.changed !== null && repo.changed > MENU_LIMITS.count) ||
      (repo.conflicts !== null && repo.conflicts > MENU_LIMITS.count)
    ) {
      return "Native menu repository counts exceed their limit";
    }
  }
  if (state.activePath !== null && !paths.has(state.activePath)) {
    return "Native menu active repository is missing from the switcher";
  }
  if (
    (state.activePath !== null && byteLength(state.activePath) > MENU_LIMITS.path) ||
    state.trayDetails.length > MENU_LIMITS.trayDetails ||
    state.trayDetails.some(over) ||
    over(state.traySummary.text) ||
    over(state.trayDetail) ||
    (state.trayTitle !== null &&
      Array.from(state.trayTitle).length > MENU_LIMITS.trayTitleChars)
  ) {
    return "Native menu text exceeds its limit";
  }
  if (
    state.agentsWaiting > MENU_LIMITS.agentsWaiting ||
    state.agentsRunning > MENU_LIMITS.agentsWaiting ||
    state.agentsInformational > MENU_LIMITS.agentsWaiting
  ) {
    return "Native menu agent count exceeds its limit";
  }
  const requestIds = new Set<string>();
  for (const req of state.agentRequests) {
    if (
      !req.id ||
      byteLength(req.id) > MENU_LIMITS.agentRequestIdBytes ||
      /[\u0000-\u001f\u007f-\u009f]/.test(req.id) ||
      requestIds.has(req.id) ||
      !(MENU_AGENT_SOURCES as readonly string[]).includes(req.source) ||
      !(MENU_AGENT_PROVIDERS as readonly string[]).includes(req.provider) ||
      !(MENU_AGENT_URGENCIES as readonly string[]).includes(req.urgency) ||
      !req.agentLabel ||
      over(req.agentLabel) ||
      over(req.repoLabel) ||
      (req.repoPath !== null && (!req.repoPath || byteLength(req.repoPath) > MENU_LIMITS.path)) ||
      !req.reason ||
      over(req.reason) ||
      (req.detail !== null && over(req.detail))
    ) {
      return "Native menu state contains an invalid agent request";
    }
    requestIds.add(req.id);
  }
  const accelerators = Object.entries(state.accelerators ?? {});
  if (accelerators.length > MENU_LIMITS.accelerators) {
    return "Native menu overrides exceed their entry limit";
  }
  for (const [, accel] of accelerators) {
    if (!accel || byteLength(accel) > 64 || /[\u0000-\u001f\u007f-\u009f]/.test(accel)) {
      return "Native menu accelerator override is invalid";
    }
  }
  return null;
}

/**
 * Serde rejects the whole payload before `validate` ever runs when a field
 * cannot inhabit its Rust type, so a count that is negative, fractional or
 * past `u32::MAX` wedges the menu just as thoroughly as a broken invariant —
 * and silently, with a deserialization error rather than a named branch.
 * Asserted alongside `menuStateProblem` in the suites.
 */
export function menuStateWireProblem(state: MenuState): string | null {
  const u32 = (value: number | null, field: string) =>
    value === null || (Number.isInteger(value) && value >= 0 && value <= 0xff_ff_ff_ff)
      ? null
      : `${field} is not a u32: ${value}`;
  const card = state.status;
  const fields: [number | null, string][] = [
    [card.changed, "status.changed"],
    [card.staged, "status.staged"],
    [card.conflicts, "status.conflicts"],
    [card.ahead, "status.ahead"],
    [card.behind, "status.behind"],
    [card.stashes, "status.stashes"],
    [card.elsewhere, "status.elsewhere"],
    [state.agentsWaiting, "agentsWaiting"],
    [state.agentRequestsHidden, "agentRequestsHidden"],
    [state.agentsRunning, "agentsRunning"],
    [state.agentsInformational, "agentsInformational"],
    ...state.repositories.flatMap<[number | null, string]>((repo) => [
      [repo.changed, `repositories[${repo.path}].changed`],
      [repo.conflicts, `repositories[${repo.path}].conflicts`],
    ]),
  ];
  for (const [value, field] of fields) {
    const problem = u32(value, field);
    if (problem) return problem;
  }
  const fetched = card.fetchedAt;
  if (fetched !== null && !Number.isSafeInteger(fetched)) {
    return `status.fetchedAt is not an i64: ${fetched}`;
  }
  for (const req of state.agentRequests) {
    if (req.atMs !== null && !Number.isSafeInteger(req.atMs)) {
      return `agentRequests[${req.id}].atMs is not an i64: ${req.atMs}`;
    }
  }
  return null;
}

const DECODER = new TextDecoder();

/**
 * Shortens `text` to at most `max` UTF-8 bytes, never splitting a character.
 *
 * Cuts the encoded bytes and then walks back off any partial sequence, rather
 * than dropping code points and re-measuring: the strings that reach here are
 * the oversized ones by definition, and re-measuring each candidate is
 * quadratic in exactly the case this exists to handle.
 */
export function clampText(text: string, max: number): string {
  const bytes = ENCODER.encode(text);
  if (bytes.length <= max) return text;
  let end = max;
  // A UTF-8 continuation byte is 0b10xxxxxx; walk back to the sequence's lead.
  while (end > 0 && (bytes[end - 1] & 0b1100_0000) === 0b1000_0000) end -= 1;
  if (end > 0) {
    const lead = bytes[end - 1];
    const width = lead < 0x80 ? 1 : lead < 0xe0 ? 2 : lead < 0xf0 ? 3 : 4;
    // Keep that character only when all of it fits inside the budget.
    end = end - 1 + width <= max ? end - 1 + width : end - 1;
  }
  return DECODER.decode(bytes.subarray(0, end));
}

/** A count serde will take as `u32` and `validate` will accept, or null. */
export function clampCount(value: number | null, max: number = MENU_LIMITS.count): number | null {
  if (value === null || !Number.isFinite(value)) return null;
  return Math.min(Math.max(Math.trunc(value), 0), max);
}

/**
 * A payload the native side will accept, repaired if it would not have been.
 *
 * `buildMenuState` is total, and the suites hold it to that — but "total" is a
 * property of today's code, and the cost of it lapsing is out of all proportion
 * to the mistake. A refusal from `cmd_set_menu_state` applies nothing, so the
 * menu bar, the tray and the status popover stop tracking the workspace
 * entirely and stay stopped: every later payload is refused for the same
 * reason. That is how one wrong field became an inert application.
 *
 * So the last thing between the builder and the IPC boundary is a check, and a
 * repair rather than a refusal of our own. The switcher is dropped whole rather
 * than patched row by row, because its rule is an agreement between two fields
 * and a half-corrected switcher is how the original defect looked. Everything
 * else is clamped to something sendable. A reader loses the repository list;
 * they do not lose the menu.
 *
 * The problem is returned rather than swallowed: a repair that nobody hears
 * about is a bug that never gets fixed.
 *
 * The final fall back to `fallbackMenuState` is unreachable while the clamps
 * above cover every field — and that is the point of it. The way this fails
 * again is a new field on `MenuState` that nobody thought to clamp here, which
 * is precisely the case the clamps cannot anticipate and a known-good payload
 * can. Its own test pins that payload as sendable.
 */
export function sendableMenuState(state: MenuState): { state: MenuState; problem: string | null } {
  const problem = menuStateWireProblem(state) ?? menuStateProblem(state);
  if (problem === null) return { state, problem: null };

  const labels: MenuLabel[] = [];
  const seen = new Set<string>();
  for (const label of state.labels) {
    if (!isKnownAction(label.id) || seen.has(label.id)) continue;
    if (labels.length >= MENU_LIMITS.labels) break;
    seen.add(label.id);
    labels.push({ id: label.id, text: clampText(label.text, MENU_LIMITS.text) });
  }
  const card = state.status;
  const agentRequests: MenuAgentRequest[] = [];
  const seenRequests = new Set<string>();
  for (const req of state.agentRequests) {
    const cleanId = req.id.replace(/[\u0000-\u001f\u007f-\u009f]/g, "");
    if (!cleanId || byteLength(cleanId) > MENU_LIMITS.agentRequestIdBytes || seenRequests.has(cleanId)) {
      continue;
    }
    if (agentRequests.length >= MENU_LIMITS.agentRequests) break;
    seenRequests.add(cleanId);
    const agentLabel = clampText(req.agentLabel, MENU_LIMITS.text) || "Agent";
    const reason = clampText(req.reason, MENU_LIMITS.text) || "Needs attention";
    const repoPath =
      req.repoPath !== null && req.repoPath.length > 0 && byteLength(req.repoPath) <= MENU_LIMITS.path
        ? req.repoPath
        : null;
    agentRequests.push({
      id: cleanId,
      source: (MENU_AGENT_SOURCES as readonly string[]).includes(req.source)
        ? req.source
        : "terminal",
      provider: (MENU_AGENT_PROVIDERS as readonly string[]).includes(req.provider)
        ? req.provider
        : "other",
      agentLabel,
      repoLabel: clampText(req.repoLabel, MENU_LIMITS.text),
      repoPath,
      urgency: (MENU_AGENT_URGENCIES as readonly string[]).includes(req.urgency)
        ? req.urgency
        : "blocking",
      reason,
      detail: req.detail === null ? null : clampText(req.detail, MENU_LIMITS.text),
      atMs: req.atMs !== null && Number.isSafeInteger(req.atMs) ? req.atMs : null,
    });
  }
  const repaired: MenuState = {
    ...state,
    enabled: state.enabled.filter(isKnownAction).slice(0, MENU_LIMITS.enabled),
    checked: state.checked
      .filter((id) => isKnownAction(id) && isCheckable(id))
      .slice(0, MENU_LIMITS.checked),
    labels,
    repositories: [],
    repositoriesHidden: 0,
    activePath: null,
    trayDetails: state.trayDetails
      .slice(0, MENU_LIMITS.trayDetails)
      .map((row) => clampText(row, MENU_LIMITS.text)),
    traySummary: {
      id: (TRAY_SUMMARY_IDS as readonly string[]).includes(state.traySummary.id)
        ? state.traySummary.id
        : "open",
      text: clampText(state.traySummary.text, MENU_LIMITS.text),
    },
    trayDetail: clampText(state.trayDetail, MENU_LIMITS.text),
    agentsWaiting: clampCount(state.agentsWaiting, MENU_LIMITS.agentsWaiting) ?? 0,
    agentRequests,
    agentRequestsHidden:
      agentRequests.length < MENU_LIMITS.agentRequests
        ? 0
        : (clampCount(state.agentRequestsHidden, MENU_LIMITS.agentsWaiting) ?? 0),
    agentsRunning: clampCount(state.agentsRunning, MENU_LIMITS.agentsWaiting) ?? 0,
    agentsInformational: clampCount(state.agentsInformational, MENU_LIMITS.agentsWaiting) ?? 0,
    trayTitle:
      state.trayTitle === null
        ? null
        : Array.from(state.trayTitle).slice(0, MENU_LIMITS.trayTitleChars).join(""),
    accelerators: Object.fromEntries(
      Object.entries(state.accelerators ?? {})
        .filter(([id, accel]) => isKnownAction(id) && typeof accel === "string" && accel.length > 0)
        .slice(0, MENU_LIMITS.accelerators)
        .map(([id, accel]) => [id, clampText(accel.replace(/[\u0000-\u001f\u007f-\u009f]/g, "") || "Cmd+K", 64)]),
    ),
    status: {
      ...card,
      repository: clampText(card.repository, MENU_LIMITS.text),
      branch: clampText(card.branch, MENU_LIMITS.text),
      headline: clampText(card.headline, MENU_LIMITS.text),
      primaryLabel: clampText(card.primaryLabel, MENU_LIMITS.text),
      upstream: card.upstream === null ? null : clampText(card.upstream, MENU_LIMITS.text),
      operation: card.operation === null ? null : clampText(card.operation, MENU_LIMITS.text),
      activity: card.activity === null ? null : clampText(card.activity, MENU_LIMITS.text),
      tone: (MENU_TONES as readonly string[]).includes(card.tone) ? card.tone : "neutral",
      watchStatus: (MENU_WATCH_STATUSES as readonly string[]).includes(card.watchStatus)
        ? card.watchStatus
        : "unknown",
      changed: clampCount(card.changed),
      staged: clampCount(card.staged),
      conflicts: clampCount(card.conflicts),
      ahead: clampCount(card.ahead),
      behind: clampCount(card.behind),
      stashes: clampCount(card.stashes),
      elsewhere: clampCount(card.elsewhere) ?? 0,
      fetchedAt: Number.isSafeInteger(card.fetchedAt) ? card.fetchedAt : null,
    },
  };
  const remaining = menuStateWireProblem(repaired) ?? menuStateProblem(repaired);
  return { state: remaining === null ? repaired : fallbackMenuState(state), problem };
}

/**
 * The payload of last resort: what the native side already starts up with.
 *
 * Mirrors `MenuState::default()`, which `validate` accepts by construction, and
 * carries across only the two preferences that decide where the app lives — a
 * reader who asked for a menu-bar-only GitPulse must not get their Dock icon
 * back because a status card was malformed.
 */
export function fallbackMenuState(state: MenuState): MenuState {
  return {
    enabled: [...MENU_ACTION_IDS],
    checked: [],
    labels: [],
    repositories: [],
    repositoriesHidden: 0,
    activePath: null,
    showStatusIcon: state.showStatusIcon,
    hideDockWhenClosed: state.hideDockWhenClosed,
    trayTitle: null,
    trayDetails: [],
    traySummary: { id: "open", text: "Open a repository…" },
    trayDetail: "Waylode",
    // Startup knows of no agent. Unlike the two preferences above, a count from
    // a payload that could not be repaired is not one to trust.
    agentsWaiting: 0,
    agentRequests: [],
    agentRequestsHidden: 0,
    agentsRunning: 0,
    agentsInformational: 0,
    status: {
      repository: "Waylode",
      branch: "",
      changed: null,
      staged: null,
      conflicts: null,
      ahead: null,
      behind: null,
      upstream: null,
      headline: "Your work, at a glance",
      tone: "neutral",
      primaryLabel: "Open repository",
      watchStatus: "unknown",
      reduceMotion: state.status.reduceMotion,
      stashes: null,
      operation: null,
      activity: null,
      elsewhere: 0,
      fetchedAt: null,
    },
  };
}
