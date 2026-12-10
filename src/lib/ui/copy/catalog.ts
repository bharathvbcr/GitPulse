/**
 * Centralized typed copy catalog and brand tokens for Waylode.
 *
 * Pure TypeScript with zero runtime DOM, Svelte, or Tauri dependencies so
 * Node lint scripts (`scripts/design-lint.mjs`) and unit tests can import it
 * directly without a bundler.
 *
 * Every visible string registered here is validated against `BANNED_UI_TERMS`
 * in `src/lib/ui/copy/catalog.test.ts` and `scripts/design-lint.mjs`.
 */

/** Canonical user-facing product name. */
export const PRODUCT_BRAND = "Waylode" as const;

/** External companion tools whose product names remain distinct from Waylode. */
export const EXTERNAL_TOOLS = {
  manvi: "Manvi",
  manviPolicy: "Manvi policy",
} as const;

export const COPY_CATALOG = {
  navigation: {
    work: {
      label: "Work",
      summary: `Everything in flight: worktrees, pull requests, CI runs and ${EXTERNAL_TOOLS.manviPolicy} verdicts. Branch chains, blocked items and a parked merge sort first.`,
      paletteCommand: "Open Work — tasks, worktrees, PRs, runs and verdicts",
    },
    agents: {
      label: "Agents",
      summary:
        "Coding agents as conversations: what the agent read, ran and edited, permission requests with the change they propose, and what each turn changed. Runs here or on an SSH host.",
      paletteCommand: "Open Agents — agent conversations and their live changes",
      shortcutLabel: "Open Agents",
    },
  },

  settings: {
    commitTypeAssistant: {
      heading: "Commit type assistant",
      askLabel: "Ask local assistant on ambiguous commit types",
      askDescription:
        "Off by default. When the staged change has no clear type, the staged diff is sent to the local commit type assistant process on this computer, over a local socket. This is separate from AI commit-message generation, which has its own consent. Its answer can only pre-select the type in the draft you edit.",
      recordLabel: "Record commit type feedback (local only)",
      recordDescription:
        "Off by default. Keeps counts about ambiguous drafts and the type you committed — never the patch or the message — in a local folder on this computer. Nothing is uploaded.",
      collectForcedOffNotice:
        "Local recording is disabled by environment configuration, so nothing is recorded.",
    },
    statusBar: {
      manviBadge: `${EXTERNAL_TOOLS.manviPolicy} badge`,
      manviStatusLabel: `${EXTERNAL_TOOLS.manviPolicy} status`,
      manviStatusDescription:
        "Policy and local-model status: in the status bar on a repository, in the title bar on Fleet, Agents and Tasks.",
      manviStatusAriaLabel: `Show ${EXTERNAL_TOOLS.manviPolicy} status`,
    },
    manviSteward: {
      chooseModelButton: `Choose ${EXTERNAL_TOOLS.manvi} model`,
      enableLabel: `Enable ${EXTERNAL_TOOLS.manviPolicy} system steward (global default)`,
      enableDescription: `On by default once ${EXTERNAL_TOOLS.manvi} has a configured cloud model (explicit cloud selection, ~/.anthropic-accounts, or a saved Keychain Claude key) or local model. Runs on the interval below and wakes early when host load enters severe pressure.`,
    },
    taskAssist: {
      sectionAriaLabel: `${EXTERNAL_TOOLS.manviPolicy} task assist`,
      drafting: `${EXTERNAL_TOOLS.manvi} is drafting…`,
      waitingForCancellation: "Waiting for cancellation…",
      waitingToStart: "Waiting to start.",
    },
    profiles: {
      fullSuiteSummary: `Every view, surface, Agents, DevMap, ${EXTERNAL_TOOLS.manvi}, and live background worker enabled.`,
    },
  },

  agents: {
    threadsLabel: "Agent threads",
    threadLabel: "Agent thread",
    newThread: "New agent thread",
    newThreadTitle: "Start a new agent thread",
    newThreadPalette: "New agent thread — ask an agent in a conversation",
    askAboutOpenFilePalette: "Ask about the open file in Agents",
    sendToAgents: "Send to Agents",
    askAgents: "Ask Agents",
    askAgentsToReadIt: "Ask Agents to read it",
    openConversationTitle: "Open this conversation in Agents",
    bringBackToAgents: "Bring back to Agents",
    customizeAgents: "Customize Agents",
    restoreDefaultsTitle: "Restore all Agents layout and display defaults",
    composerSettingsDescription: "Open Agents layout and behavior settings",
    noApprovalsWaiting: "No agent approvals or questions waiting.",
    threadEnded: "That agent thread has ended.",
    nextWaitingHud: "Next waiting agent",
    alertsSeverityPrefix: "Routes agent alerts by severity",
    openedComposerWithReviewComments: (count: number) =>
      `Opened Agents composer with ${count} review comment${count === 1 ? "" : "s"}.`,
    editedByThreadTitle: (title: string) => `Edited by the agent thread “${title}”`,
    discardActiveThreadWarning: (title: string, path: string) =>
      `The agent thread "${title}" is editing ${path} right now. Discard all uncommitted changes to ${path}?`,
    removeThreadFromList: (title: string) => `Removes “${title}” from the Agents list`,
    openThreadAriaLabel: (title: string) => `Open agent thread ${title}`,
    endThreadAriaLabel: (title: string) => `End agent thread ${title}`,
    oneThreadPerWorktreeTitle:
      "Agents runs one thread per worktree, so a thread never shares its checkout",
    anotherThreadRequiresWorktreeToast:
      "Another agent thread is working in this repository, so a new worktree is required.",
    anotherThreadNeedsWorktreeHint:
      "Another agent thread is working in this repository; a thread needs a worktree of its own.",
    maxPanesToast: (maxPanes: number) =>
      `Close a pane first: Agents shows at most ${maxPanes} conversations side by side.`,
    hostUnreachable: (error: string) => `Agents couldn't reach its host: ${error}`,
    agentThreadCount: (count: number) => `${count} agent ${count === 1 ? "thread" : "threads"}`,
    waitingAttentionReason: (waiting: number) =>
      waiting === 1
        ? "1 agent thread is waiting for your answer"
        : `${waiting} agent threads are waiting for your answer`,
    failedAttentionReason: (failed: number) =>
      failed === 1 ? "An agent thread failed" : `${failed} agent threads failed`,
    threadLabelWithTitle: (title: string, note = "") => `Agent: ${title}${note}`,
    productTourViewsDetail: "Work, Agents, Code, History, and Insights across 11 focused lenses.",
    agentFocusEnterTitle: (shortcut: string) =>
      `Enter Agent Focus mode: keep Work, Agents, and Terminal dock front and center (${shortcut})`,
    keymap: {
      toggleFocusDescription: "Hide secondary views and focus on Work, Agents, and Terminal dock",
      approveLabel: "Approve agent request",
      approveDescription: "Approve active agent permission request",
      denyLabel: "Deny agent request",
      denyDescription: "Deny active agent permission request",
      nextWaitingLabel: "Next waiting agent thread",
      nextWaitingDescription: "Jump to the next agent thread waiting for your input",
      prevWaitingLabel: "Previous waiting agent thread",
      prevWaitingDescription: "Jump to the previous agent thread waiting for your input",
    },
  },

  conflicts: {
    proposals: {
      title: `${PRODUCT_BRAND} conflict proposals`,
      helper:
        "Review saved merge suggestions for this repository, then apply resolved files to your working tree.",
      selectPlaceholder: "Choose a saved proposal…",
      selectAriaLabel: "Saved conflict proposal",
      refreshList: "Refresh list",
      loadProposal: "Load proposal",
      loading: "Loading…",
      applyAction: "Apply resolved files",
      applying: "Applying resolved files…",
      resolvedSnapshotPrefix: "Resolved snapshot",
      noSavedProposals: "No saved proposals found",
    },
  },

  history: {
    turnCheckpoints: {
      emptyFiltered: "No turns match filter.",
      emptyRecorded: "No turn checkpoints recorded yet.",
      emptyHint: "Agent turn snapshots appear here as conversations make changes.",
    },
    reflog: {
      headMovesLabel: "HEAD moves",
      headMovesTitle: "Git reflog entries for HEAD",
      agentOpsLabel: "Agent ops",
      agentOpsTitle: "Pre-write snapshots recorded before gated agent Git writes",
      emptyOpsTitle: "No agent op snapshots",
      emptyOpsHint: "Gated agent Git writes record restorable snapshots here.",
    },
  },

  dialogs: {
    confirmUninstall: (tool: string) => ({
      title: `Remove ${tool}?`,
      message: `Removes the ${PRODUCT_BRAND}-owned ${tool} binary if it lives in the app bin directory. A cargo or go install on PATH is left on disk.`,
      confirmLabel: "Remove",
    }),
    handoff: {
      continueInAgentsTitle: "Continue in Agents",
      continueInAgentsTooltip:
        "Move this conversation to Agents, with its earlier turns, and end this tab's session",
      continueInAgentsMessage: (root: string, bypassSuffix: string) =>
        `Moves this conversation to an agent thread in ${root}, with its earlier turns. ` +
        `This tab's session ends first, then Agents resumes the same conversation ` +
        `${bypassSuffix}. You can hand it back to a terminal at any time.`,
      moveToAgentsConfirm: "Move to Agents",
      moveAndBypassConfirm: "Move and run in Bypass",
      moveToTerminalMessage: (modeNote: string) =>
        `The agent for this thread ends first; the terminal resumes the same conversation with the same permission mode${modeNote} You can bring it back to Agents once the terminal session ends.`,
      noTerminalRunningToast:
        "No terminal tab is running this conversation now; bring it back to Agents to continue.",
      agentDidNotStop: "The agent did not stop in time. Nothing was moved.",
      onlyClaudeCanMove: "Only a Claude Code tab's conversation can move to Agents.",
      unknownConversation: `${PRODUCT_BRAND} cannot tell which Claude Code conversation this tab is running.`,
      terminalTabGone: "That terminal tab is gone.",
      continuedFromTerminal: "Continued from a terminal",
      terminalStillRunning:
        "The terminal tab did not end in time, so the conversation stayed there. Close the tab and try again.",
      worktreeAlreadyBusy:
        "An agent thread is already working in this worktree. End it first; nothing was moved.",
      maxThreadsRunning: (maxThreads: number) =>
        `${maxThreads} agent threads are already running. End one first; nothing was moved.`,
      couldntStartInAgents: (why: string, conversationId: string) =>
        `Couldn't start it in Agents: ${why} The conversation is intact; resume it in a Claude Code tab with its id ${conversationId}.`,
      historyEndNotice: "Earlier turns from before this conversation moved to Agents are above.",
    },
  },

  agentPrompts: {
    unsavedTaskDraftHeading: `# Unsaved ${PRODUCT_BRAND} task draft`,
    unsavedTaskDraftNote:
      "This has not been saved. Treat these fields as the author's current intent, not a stored revision.",
    mailboxNoHook: (until: string) =>
      `Queued for the session. No ${PRODUCT_BRAND} hook was waiting on it when this was sent, so it is shown only if a hook on the session picks it up.${until} Queued is not read.`,
    healthDependencies: {
      attached: `${PRODUCT_BRAND} Health attached the report it is showing, below.`,
      notAttached: `${PRODUCT_BRAND} Health did not attach a dependency report. Nothing was measured for this prompt; its absence is not evidence that the dependencies are clean. Run the repository's own audit commands before changing anything.`,
      returnStep: `6. Run the tests and the audit again and report what changed and what remains. Return to ${PRODUCT_BRAND} Health and press Scan local; do not claim the findings are resolved until that scan has been checked.`,
    },
    healthSecrets: {
      attached: (secondOpinionRan: boolean) =>
        `${PRODUCT_BRAND} Health attached the ${secondOpinionRan ? "in-process and Kingfisher" : "in-process"} secrets scan it is showing, below. It lists rule, path, line and location only; it may be stale, partial or capped exactly as its verdict says, so it is a starting list, not the whole answer.`,
      notAttached: `${PRODUCT_BRAND} Health did not attach a secrets scan. Nothing was measured for this prompt; the absence of findings here is not evidence that the repository is free of secrets.`,
      measureStep: `1. Confirm the checkout below and read AGENTS.md / CLAUDE.md. Measure first: run a read-only secret scanner the repository already uses (${PRODUCT_BRAND}'s own scan is in-process, and Kingfisher is its second opinion on Rescan) and record whether it read every input. A partial or failed scan is not a clean result.`,
      returnStep: `5. Re-run the scanner, then return to ${PRODUCT_BRAND} Health and rescan Secrets; do not claim the repository is clean until that scan has been checked.`,
    },
    healthStorage: {
      notAttached: `${PRODUCT_BRAND} Health did not attach a storage scan. No sizes were measured for this prompt; an empty list here is not evidence that nothing can be reclaimed.`,
      returnStep: `5. Return the measured sizes, the proposal and what you skipped. After any approved change, return to ${PRODUCT_BRAND} Storage and rescan; do not claim space was reclaimed until that scan has been checked.`,
    },
    collaborationInbox: (threadKey: string) =>
      `Coordinate progress and post updates on ${PRODUCT_BRAND} inbox thread "${threadKey}".`,
    selectionOmittedFirstLine: (left: number, range: string, maxBytes: number) =>
      `[${PRODUCT_BRAND}: ${left} ${left === 1 ? "line" : "lines"} not included (${range}); the first line alone exceeds the ${maxBytes}-byte limit]`,
    selectionOmittedMore: (left: number, range: string, maxBytes: number) =>
      `[${PRODUCT_BRAND}: ${left} more ${left === 1 ? "line" : "lines"} not included (${range}); ${maxBytes}-byte limit]`,
    selectionOmittedAll: (lineCount: number) =>
      `[${PRODUCT_BRAND}: ${lineCount} lines not included]`,
    contextClipNote: `\n\n[${PRODUCT_BRAND} context clipped; inspect the repository for the remaining details.]`,
  },
} as const;

export interface CatalogEntry {
  readonly key: string;
  readonly text: string;
}

/**
 * Sample arguments for parameterized catalog functions so validation checks
 * every template string in `COPY_CATALOG` without leaving dynamic entries
 * uninspected.
 */
const SAMPLE_ARGS: Readonly<Record<string, readonly unknown[]>> = {
  "agents.openedComposerWithReviewComments": [2],
  "agents.editedByThreadTitle": ["Fix build"],
  "agents.discardActiveThreadWarning": ["Fix build", "src/main.ts"],
  "agents.removeThreadFromList": ["Fix build"],
  "agents.openThreadAriaLabel": ["Fix build"],
  "agents.endThreadAriaLabel": ["Fix build"],
  "agents.maxPanesToast": [3],
  "agents.hostUnreachable": ["connection closed"],
  "agents.agentThreadCount": [2],
  "agents.waitingAttentionReason": [2],
  "agents.failedAttentionReason": [1],
  "agents.threadLabelWithTitle": ["Fix build", ""],
  "agents.agentFocusEnterTitle": ["⌘⇧F"],
  "dialogs.confirmUninstall": ["Manvi"],
  "dialogs.handoff.continueInAgentsMessage": ["/workspace/app", "with the same permission mode"],
  "dialogs.handoff.moveToTerminalMessage": ["."],
  "dialogs.handoff.maxThreadsRunning": [3],
  "dialogs.handoff.couldntStartInAgents": ["connection closed", "conv-123"],
  "agentPrompts.mailboxNoHook": [""],
  "agentPrompts.healthSecrets.attached": [true],
  "agentPrompts.collaborationInbox": ["thread-1"],
  "agentPrompts.selectionOmittedFirstLine": [3, "lines 1-3", 8192],
  "agentPrompts.selectionOmittedMore": [5, "lines 10-14", 8192],
  "agentPrompts.selectionOmittedAll": [10],
};

function walkCatalog(node: unknown, prefix: string, out: CatalogEntry[]): void {
  if (typeof node === "string") {
    out.push({ key: prefix, text: node });
    return;
  }
  if (typeof node === "function") {
    const args = SAMPLE_ARGS[prefix];
    if (!args) {
      throw new Error(`Missing SAMPLE_ARGS entry for parameterized catalog key "${prefix}"`);
    }
    walkCatalog((node as (...a: unknown[]) => unknown)(...args), prefix, out);
    return;
  }
  if (node && typeof node === "object") {
    for (const [k, v] of Object.entries(node)) {
      walkCatalog(v, prefix ? `${prefix}.${k}` : k, out);
    }
  }
}

/**
 * Flattens `PRODUCT_BRAND`, `EXTERNAL_TOOLS`, and every string or template
 * entry in `COPY_CATALOG` into `(key, text)` pairs for lint and test checks.
 */
export function collectCatalogEntries(): readonly CatalogEntry[] {
  const out: CatalogEntry[] = [
    { key: "PRODUCT_BRAND", text: PRODUCT_BRAND },
  ];
  walkCatalog(EXTERNAL_TOOLS, "EXTERNAL_TOOLS", out);
  walkCatalog(COPY_CATALOG, "", out);
  return out;
}
