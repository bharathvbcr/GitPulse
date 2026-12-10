/**
 * Lightweight, zero-dependency typed terminology catalog and i18n seam.
 *
 * All user-facing copy for migrated surfaces resolves through `t(key, params)`
 * with compile-time checking of both catalog keys and `{placeholder}` names.
 */

import { BRAND, CATALOG_LOCALE } from "./brand";

export const CATALOG_EN = {
  // ── Tools ──────────────────────────────────────────────────────────────────
  "tools.confirmUninstall.title": "Remove {tool}?",
  "tools.confirmUninstall.message":
    `Removes the ${BRAND.app}-owned {tool} binary if it lives in the app bin directory. A cargo or go install on PATH is left on disk.`,
  "tools.confirmUninstall.confirmLabel": "Remove",

  // ── Agents (handoff, mailbox, prompts, shell, terminal) ────────────────────
  "agents.handoff.tabGone": "That terminal tab is gone.",
  "agents.handoff.claudeOnly": `Only a Claude Code tab's conversation can move to ${BRAND.maviChat}.`,
  "agents.handoff.unknownConversation": `${BRAND.app} cannot tell which Claude Code conversation this tab is running.`,
  "agents.handoff.continuedTitle": "Continued from a terminal",

  "agents.sendToAgent.queuedListening":
    "Queued. A hook is waiting on the session, so it should be shown to the agent within a moment.{until} Queued is not read.",
  "agents.sendToAgent.queuedNoHook":
    `Queued for the session. No ${BRAND.app} hook was waiting on it when this was sent, so it is shown only if a hook on the session picks it up.{until} Queued is not read.`,

  "agents.healthPrompts.depsAttached": `${BRAND.app} Health attached the report it is showing, below.`,
  "agents.healthPrompts.depsMissing":
    `${BRAND.app} Health did not attach a dependency report. Nothing was measured for this prompt; its absence is not evidence that the dependencies are clean. Run the repository's own audit commands before changing anything.`,
  "agents.healthPrompts.depsReturnToHealth":
    `6. Run the tests and the audit again and report what changed and what remains. Return to ${BRAND.app} Health and press Scan local; do not claim the findings are resolved until that scan has been checked.`,

  "agents.shell.maviViewName": BRAND.maviChat,
  "agents.shell.firstRunTitle": `${BRAND.devCouncil} & ${BRAND.manviPolicy} setup`,
  "agents.shell.firstRunBody":
    `Install ${BRAND.devCouncil} (${BRAND.devMap} + Analysis suite) and ${BRAND.manviPolicy} in one step, or connect Claude Code, Codex, and Cursor to ${BRAND.app}'s MCP server — core Git works without either.`,
  "agents.shell.firstRunInstallAction": `Install ${BRAND.devCouncil} & ${BRAND.manviPolicy}`,
  "agents.shell.firstRunConnectAction": "Connect agent",
  "agents.shell.firstRunDismissAction": "Dismiss",

  "agents.terminal.maviGroupLabel": BRAND.maviChat,
  "agents.terminal.newMaviThreadTitle": `Start a conversation with an agent in ${BRAND.maviChat}, the chat view for agents`,
  "agents.terminal.newMaviThread": `New ${BRAND.maviChat} thread`,
  "agents.terminal.continueInMaviTitle":
    `Move this conversation to ${BRAND.maviChat}, with its earlier turns, and end this tab's session`,
  "agents.terminal.continueInMavi": `Continue in ${BRAND.maviChat}`,
  "agents.terminal.consoleCaption":
    `One command per run · output capped · git commands checked by ${BRAND.manviPolicy} · not a terminal`,

  // ── Onboarding ─────────────────────────────────────────────────────────────
  "onboarding.devmap.summaryPrefix": "Local symbol-level code map for",
  "onboarding.devmap.summaryMiddle": ", callers, blast radius, and affected tests. Choose",
  "onboarding.devmap.summaryInstallPrefix": "to also install",
  "onboarding.devmap.summaryForPolicy": `for ${BRAND.manviPolicy}.`,

  // ── Conflicts ──────────────────────────────────────────────────────────────
  "conflicts.proposals.summary": "Staged conflict proposals",
  "conflicts.proposals.refPlaceholder": "Proposal ref name…",
  "conflicts.proposals.refreshRefs": "Refresh refs",
  "conflicts.proposals.loading": "Loading…",
  "conflicts.proposals.load": "Load proposal",
  "conflicts.proposals.markerFree": "Marker-free",
  "conflicts.proposals.containsMarkers": "Contains markers",
  "conflicts.proposals.accept": "Accept proposal",
  "conflicts.proposals.ours": "Ours",
  "conflicts.proposals.theirs": "Theirs",
  "conflicts.proposals.buildingTree": "Building resolved tree…",
  "conflicts.proposals.buildTree": "Build resolved tree",
  "conflicts.proposals.resolvedTreePrefix": "Resolved tree",

  // ── Reflog ─────────────────────────────────────────────────────────────────
  "reflog.modes.head.label": "HEAD moves",
  "reflog.modes.head.title": "Git reflog entries for HEAD",
  "reflog.modes.ops.label": "Agent ops",
  "reflog.modes.ops.title": "Pre-write snapshots recorded before gated agent Git writes",
  "reflog.ops.emptyTitle": "No agent op snapshots",
  "reflog.ops.emptyHint":
    "Gated agent Git writes record restorable branch snapshots you can inspect and undo here.",

  // ── Settings: Agents orientation & footer ──────────────────────────────────
  "settings.agents.orientationAriaLabel": "Agent roles overview",
  "settings.agents.roles.app.title": BRAND.app,
  "settings.agents.roles.app.description": "Desktop Git client and workspace",
  "settings.agents.roles.maviChat.title": BRAND.maviChat,
  "settings.agents.roles.maviChat.description": "Conversational agent threads",
  "settings.agents.roles.manviPolicy.title": BRAND.manviPolicy,
  "settings.agents.roles.manviPolicy.description": "Local commit gates and system steward",
  "settings.footer.catalogIndicator": `Copy catalog: ${CATALOG_LOCALE.label}`,

  // ── Settings: System Steward (Manvi Policy) ────────────────────────────────
  "settings.steward.heading": `System steward (${BRAND.manviPolicy})`,
  "settings.steward.glossaryTooltip": "Local policy & host steward",
  "settings.steward.glossaryNote":
    `${BRAND.manviPolicy} checks Git rules and host health separately from ${BRAND.maviChat} threads.`,
  "settings.steward.runCheckTitle": `Run one ${BRAND.manviPolicy} steward check immediately`,
  "settings.steward.runCheck": "Run check",
  "settings.steward.description":
    `Uses your configured ${BRAND.manviPolicy} model (cloud or local) every few minutes to watch memory pressure, CPU load, thermal state and free disk space. When agent sessions ignore normal guards, the steward messages active sessions. Slowing agents under critical load and reclaiming leftover build caches when disk space is critical stay off until you switch them on below, and apply only in trusted repositories.`,
  "settings.steward.active": `${BRAND.manviPolicy} active ({mode} · {model})`,
  "settings.steward.rejectedTitle": "Anthropic rejected the API key",
  "settings.steward.uncheckedTitle": `${BRAND.manviPolicy} model not checked while steward is off`,
  "settings.steward.checkFailedTitle": `Couldn't check ${BRAND.manviPolicy} model right now`,
  "settings.steward.checkFailedFallback":
    `Couldn't query ${BRAND.manviPolicy} right now; press Run check once host load settles.`,
  "settings.steward.unavailableTitle": `${BRAND.manviPolicy} unavailable`,
  "settings.steward.unavailableFallback":
    `Install or update ${BRAND.manviPolicy} so the system steward can monitor this computer.`,
  "settings.steward.missingTitle": `${BRAND.manviPolicy} model not configured yet`,
  "settings.steward.missingFallback":
    `Choose a cloud Claude model or a local model server for ${BRAND.manviPolicy} so the steward can monitor this computer.`,
  "settings.steward.chooseModel": `Choose ${BRAND.manviPolicy} model`,

  // ── Settings: Commit type helper (local classifier) ────────────────────────
  "settings.commitTypeHelper.heading": "Commit type helper",
  "settings.commitTypeHelper.glossaryTooltip": "Local commit classification",
  "settings.commitTypeHelper.suggestLabel": "Suggest commit type locally",
  "settings.commitTypeHelper.suggestDescription":
    "Off by default. When the staged change has no clear type, the staged diff is sent to the local commit-type helper process on this computer, over a local socket. This is separate from AI commit-message generation, which has its own consent. Its answer can only pre-select the type in the draft you edit.",
  "settings.commitTypeHelper.recordLabel": "Save local commit type statistics",
  "settings.commitTypeHelper.recordDescription":
    "Off by default. Keeps counts about ambiguous drafts and the type you committed — never the patch or the message — in a local folder on this computer. Nothing is uploaded.",
  "settings.commitTypeHelper.pausedByEnv": "Local recording paused by system environment setting.",
  "settings.commitTypeHelper.tryAgain": "Try again",

  // ── Settings: Custom CLI launchers ─────────────────────────────────────────
  "settings.customLaunchers.heading": "Custom CLI launchers",
  "settings.customLaunchers.description":
    "Define bring-your-own CLI tools (OpenCode, Gemini CLI, Goose, Cursor Agent, or background protocol servers).",
  "settings.customLaunchers.empty": "No custom CLI launchers configured.",
  "settings.customLaunchers.modeAriaLabel": "Launcher mode",
  "settings.customLaunchers.mode.terminal": "Interactive terminal",
  "settings.customLaunchers.mode.acp": "Background process (ACP)",
} as const;

export type CatalogMap = typeof CATALOG_EN;
export type CatalogKey = keyof CatalogMap;

type ExtractParamNames<S extends string> =
  S extends `${string}{${infer Param}}${infer Rest}`
    ? Param | ExtractParamNames<Rest>
    : never;

export type CatalogParams<K extends CatalogKey> =
  ExtractParamNames<CatalogMap[K]> extends never
    ? undefined
    : Record<ExtractParamNames<CatalogMap[K]>, string | number>;

type NoParamCatalogKey = {
  [K in CatalogKey]: ExtractParamNames<CatalogMap[K]> extends never ? K : never;
}[CatalogKey];

type ParamCatalogKey = Exclude<CatalogKey, NoParamCatalogKey>;

export function t<K extends NoParamCatalogKey>(key: K): string;
export function t<K extends ParamCatalogKey>(key: K, params: CatalogParams<K>): string;
export function t<K extends CatalogKey>(key: K, params?: CatalogParams<K>): string {
  const template: string = CATALOG_EN[key];
  if (!params) return template;
  return template.replace(/\{([a-zA-Z0-9_]+)\}/g, (match, name: string) => {
    const value = (params as Record<string, string | number>)[name];
    return value === undefined ? match : String(value);
  });
}

export function getCatalogLocaleLabel(): string {
  return CATALOG_LOCALE.label;
}
