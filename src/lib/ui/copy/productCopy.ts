/**
 * The one place product-feature names, Git internals, and CLI tool labels are
 * decided.
 *
 * Mirrors `src/lib/ui/platformCopy.ts`: every codename (`DevCouncil`, `DevMap`,
 * `Lappi`, `Mavi`, `Manvi`), systems term (`Pure-ODB`, `waylode-ptyd`, `TF-IDF`,
 * `HEAD's reflog`), and legacy theme-import compatibility note lives here so
 * components never hardcode jargon or legacy brand strings.
 *
 * Two modes are supported:
 *   - `"plain"` (default): everyday language for newcomers and general use.
 *   - `"technical"`: exact Git internals and CLI tool names for power users.
 *
 * `scripts/product-vocabulary-contract.test.ts` enforces that regulated
 * codenames and legacy `gitpulse` copy do not appear outside this module.
 */

export type TerminologyMode = "plain" | "technical";

export const DEFAULT_TERMINOLOGY_MODE: TerminologyMode = "plain";

export function isTerminologyMode(value: unknown): value is TerminologyMode {
  return value === "plain" || value === "technical";
}

export interface TerminologyOption {
  readonly value: TerminologyMode;
  readonly label: string;
  readonly compactLabel: string;
  readonly title: string;
}

export const TERMINOLOGY_OPTIONS: readonly TerminologyOption[] = [
  {
    value: "plain",
    label: "Plain language",
    compactLabel: "Plain language",
    title: "Use everyday product and Git labels across navigation, onboarding, settings, and views",
  },
  {
    value: "technical",
    label: "Technical (Git & CLI names)",
    compactLabel: "Technical names",
    title: "Show exact Git internals and companion CLI tool names in place",
  },
];

export const TERMINOLOGY_SETTING_COPY = {
  label: "Terminology",
  ariaLabel: "Terminology mode",
  walkthroughAriaLabel: "Terminology preference",
  description:
    "Plain language uses everyday labels such as Threads, Code map, Policy checks, Commit type helper, Saved conflict proposals, and Branch movement log. Technical mode reveals Git internals and CLI tool names in place.",
  walkthroughHint: "Switch anytime in Settings → Appearance.",
} as const;

export interface ProductCopy {
  readonly mode: TerminologyMode;
  readonly names: {
    readonly threads: string;
    readonly codeMap: string;
    readonly codeMapTitle: string;
    readonly analysisSuite: string;
    readonly policy: string;
    readonly policyChecks: string;
    readonly commitTypeHelper: string;
    readonly terminalHost: string;
    readonly terminalHostCode: string | null;
    readonly conflictProposals: string;
    readonly reflog: string;
  };
  readonly views: {
    readonly maviLabel: string;
    readonly maviPaletteCommand: string;
    readonly historySummary: string;
    readonly historyPaletteCommand: string;
    readonly historyGraphSummary: string;
    readonly historyHeadMovesCommand: string;
    readonly historyHeadMovesDescription: string;
  };
  readonly onboarding: {
    readonly firstRunTitle: string;
    readonly firstRunBody: string;
    readonly firstRunInstallCta: string;
    readonly welcomeGitViewsDetail: string;
    readonly welcomeLocalPrivacyDetail: string;
    readonly dockSummary: string;
    readonly tasksFooterNote: string;
    readonly agentsInstallTitle: string;
    readonly agentsInstallCta: string;
    readonly agentsReadyNotice: string;
    readonly analysisToolName: string;
    readonly analysisToolSummary: string;
    readonly policyToolName: string;
  };
  readonly setupWizard: {
    readonly codeMapTabSubtitle: string;
    readonly componentsHeading: string;
    readonly quickInstallTitle: string;
    readonly quickInstallDetail: string;
    readonly quickInstallReady: string;
    readonly quickInstallCta: string;
    readonly codeMapCardTitle: string;
    readonly sourceNoClonePrefix: string;
    readonly sourceCloneNote: string;
    readonly policyAnalysisNotePrefix: string;
    readonly terminalInstallFullLabel: string;
  };
  readonly maviEndDialog: {
    readonly localEngineLabel: string;
    readonly localEngineHint: string;
  };
  readonly workOverview: {
    readonly blockedByPolicy: string;
  };
  readonly commitTypeHelperSettings: {
    readonly heading: string;
    readonly askLabel: string;
    readonly askDescription: string;
    readonly recordLabel: string;
    readonly recordDescription: string;
    readonly collectOffNotice: string;
  };
  readonly terminalHostSettings: {
    readonly inactivePrefix: string;
    readonly inactiveSuffix: string;
    readonly activePrefix: string;
    readonly activeSuffix: string;
    readonly idleMemoryPrefix: string;
    readonly idleMemorySuffix: string;
  };
  readonly analysisSuitePanel: {
    readonly heading: string;
    readonly checkFailureObject: string;
  };
  readonly hygiene: {
    readonly agentRulesSummary: string;
  };
  readonly settingsMeta: {
    readonly agentsSectionSummary: string;
    readonly commitHelperCatalogLabel: string;
    readonly externalToolsCatalogLabel: string;
    readonly externalToolsGroupLabel: string;
    readonly policyGroupLabel: string;
  };
  readonly codeMapIntel: {
    readonly noSymbolsIndexed: string;
  };
  readonly conflictEditor: {
    readonly proposalsSummary: string;
    readonly proposalRefPlaceholder: string;
    readonly buildButtonIdle: string;
    readonly buildButtonBusy: string;
    readonly resolvedTreePrefix: string;
  };
  readonly palette: {
    readonly workspaceHint: string;
    readonly semanticRankingNote: string;
  };
  readonly reflog: {
    readonly headerPrefix: string;
    readonly emptyTitle: string;
    readonly emptyFilterTitle: string;
    readonly truncatedNotice: string;
    readonly agentOpsTooltip: string;
    readonly agentOpsEmptyHint: string;
  };
  readonly themeFiles: {
    readonly importPrefix: string;
    readonly primaryExtension: string;
    readonly legacyCompatibilityPrefix: string;
    readonly legacyExtension: string;
    readonly importSuffix: string;
  };
}

const PLAIN_COPY: ProductCopy = {
  mode: "plain",
  names: {
    threads: "Threads",
    codeMap: "code map",
    codeMapTitle: "Code map",
    analysisSuite: "code map & analysis suite",
    policy: "Policy",
    policyChecks: "Policy checks",
    commitTypeHelper: "Commit type helper",
    terminalHost: "background terminal host",
    terminalHostCode: null,
    conflictProposals: "Saved conflict proposals",
    reflog: "Branch movement log",
  },
  views: {
    maviLabel: "Threads",
    maviPaletteCommand: "Open Threads — agent conversations and their live changes",
    historySummary:
      "What happened in this repository. The graph, the branch movement log, regression suspects and the selected commit's diff share one selection.",
    historyPaletteCommand: "Open History — the commit graph, branch movement log, suspects and diffs",
    historyGraphSummary:
      "The commit graph, the branch movement log with its recovery points, or the commits ranked as suspects for a symptom. The commit you select is described below whichever list is showing.",
    historyHeadMovesCommand: "Open Branch movement log — recovery points and history moves",
    historyHeadMovesDescription:
      "History → Graph → Branch moves · Every branch movement, including commits a reset or amend left behind.",
  },
  onboarding: {
    firstRunTitle: "Optional tools setup",
    firstRunBody:
      "Install the code map, analysis suite, and policy checks in one step, or connect Claude Code, Codex, and Cursor to Waylode's MCP server — core Git works without either.",
    firstRunInstallCta: "Install code map & policy tools",
    welcomeGitViewsDetail: "Work, Threads, Code, History, and Insights across 11 focused lenses.",
    welcomeLocalPrivacyDetail: "Explicit repository trust, policy checks, and local commit-type helpers.",
    dockSummary: "Nested splits, Browser pane, and persistent background shells across view switches.",
    tasksFooterNote:
      "The code map adds code intelligence; policy checks provide command safety and agent workflows. Configure either when you need it.",
    agentsInstallTitle: "Install code map & policy tools",
    agentsInstallCta: "Install code map & policy tools",
    agentsReadyNotice: "Code map and policy tools are installed and ready.",
    analysisToolName: "Code map & analysis suite",
    analysisToolSummary: "Structural code map for Code → Map plus local verification and search tools.",
    policyToolName: "Policy checks",
  },
  setupWizard: {
    codeMapTabSubtitle: "Code map & analysis",
    componentsHeading: "Code map & analysis components",
    quickInstallTitle: "Quick install — Code map & policy tools",
    quickInstallDetail:
      "Install the code map, local analysis tools, and policy checks in one click.",
    quickInstallReady: "Code map, analysis suite, and policy checks are ready.",
    quickInstallCta: "Install code map & policy tools",
    codeMapCardTitle: "Code map & analysis suite",
    sourceNoClonePrefix:
      "You do not need a clone for the code map, analysis suite, or policy tool",
    sourceCloneNote:
      "Clone below only if you want a local checkout (or the full Go host alongside it).",
    policyAnalysisNotePrefix:
      "Policy workbench and verification gates also use",
    terminalInstallFullLabel: "Terminal install (Full analysis suite)",
  },
  maviEndDialog: {
    localEngineLabel: "Local / policy AI",
    localEngineHint: "Uses your configured policy or local loopback model server.",
  },
  workOverview: {
    blockedByPolicy: "Policy checks blocked the last action.",
  },
  commitTypeHelperSettings: {
    heading: "Commit type helper",
    askLabel: "Suggest commit types when ambiguous",
    askDescription:
      "Off by default. When the staged change has no clear type, the staged diff is sent to the local commit-type helper on this computer over a local socket. This is separate from AI commit-message generation, which has its own consent. Its answer can only pre-select the type in the draft you edit.",
    recordLabel: "Record commit-type helper stats (local only)",
    recordDescription:
      "Off by default. Keeps counts about ambiguous drafts and the type you committed — never the patch or the message — in the helper's local folder on this computer. Nothing is uploaded.",
    collectOffNotice: "Recording is disabled by environment variable, so nothing is recorded.",
  },
  terminalHostSettings: {
    inactivePrefix: "The background terminal host",
    inactiveSuffix:
      " is not active for this session, so terminal sessions run inside Waylode and end when Waylode quits.",
    activePrefix: "Terminal sessions run in a separate background host process",
    activeSuffix:
      ", so quitting Waylode — or Waylode crashing — does not end them. The next launch lists them, replays buffered output, and reconciles any that finished; quitting asks whether to stop them or leave them running.",
    idleMemoryPrefix:
      "Balanced (default) frees off-screen GPU contexts and repository caches when unfocused or hidden (Stage 1), then hibernates the idle window after 10 minutes while keeping shells and agent sessions alive in the background terminal host",
    idleMemorySuffix:
      " (Stage 2). Off keeps the window resident; Aggressive sheds faster and hibernates under critical memory pressure.",
  },
  analysisSuitePanel: {
    heading: "Code map & analysis tools",
    checkFailureObject: "the code map and analysis tools",
  },
  hygiene: {
    agentRulesSummary: "Agent hygiene rules",
  },
  settingsMeta: {
    agentsSectionSummary:
      "MCP for agents, policy checks, local model servers, and installing optional code map and policy tools.",
    commitHelperCatalogLabel: "Commit type helper",
    externalToolsCatalogLabel: "Code map & policy tools",
    externalToolsGroupLabel: "Code map & policy",
    policyGroupLabel: "Policy checks",
  },
  codeMapIntel: {
    noSymbolsIndexed: "No code map symbols indexed for this file yet.",
  },
  conflictEditor: {
    proposalsSummary: "Saved conflict proposals",
    proposalRefPlaceholder: "refs/waylode/proposals/…",
    buildButtonIdle: "Build resolved snapshot",
    buildButtonBusy: "Building snapshot…",
    resolvedTreePrefix: "Resolved snapshot",
  },
  palette: {
    workspaceHint: "Search registered repositories; append ~ for relevance ranking",
    semanticRankingNote: "Relevance name ranking",
  },
  reflog: {
    headerPrefix: "Branch movement log",
    emptyTitle: "No branch movement entries",
    emptyFilterTitle: "No branch movement entries match",
    truncatedNotice:
      "Showing the 200 most recent branch movement entries. Older history may exist.",
    agentOpsTooltip: "Pre-write snapshots recorded before gated agent Git writes",
    agentOpsEmptyHint: "Gated agent Git writes will record restorable snapshots here.",
  },
  themeFiles: {
    importPrefix: "Save, Export and Copy JSON use the name above. Import supports ",
    primaryExtension: ".waylode-theme.json",
    legacyCompatibilityPrefix: " (and legacy ",
    legacyExtension: ".gitpulse-theme.json",
    importSuffix: ") and VS Code ",
  },
};

const TECHNICAL_COPY: ProductCopy = {
  mode: "technical",
  names: {
    threads: "Mavi",
    codeMap: "DevMap",
    codeMapTitle: "DevMap",
    analysisSuite: "DevCouncil",
    policy: "Manvi",
    policyChecks: "Manvi",
    commitTypeHelper: "Lappi",
    terminalHost: "waylode-ptyd",
    terminalHostCode: "waylode-ptyd",
    conflictProposals: "Pure-ODB conflict proposals",
    reflog: "HEAD's reflog",
  },
  views: {
    maviLabel: "Mavi",
    maviPaletteCommand: "Open Mavi — agent conversations and their live changes",
    historySummary:
      "What happened in this repository. The graph, HEAD's moves (the reflog), regression suspects and the selected commit's diff share one selection.",
    historyPaletteCommand: "Open History — the commit graph, the reflog, suspects and diffs",
    historyGraphSummary:
      "The commit graph, every movement of HEAD (the reflog) with its recovery points, or the commits ranked as suspects for a symptom. The commit you select is described below whichever list is showing.",
    historyHeadMovesCommand: "Open Reflog — HEAD movements and recovery points",
    historyHeadMovesDescription:
      "History → Graph → HEAD moves · Every movement of HEAD, including commits a reset or amend left behind.",
  },
  onboarding: {
    firstRunTitle: "DevCouncil & Manvi setup",
    firstRunBody:
      "Install DevCouncil (DevMap + Analysis suite) and Manvi in one step, or connect Claude Code, Codex, and Cursor to Waylode's MCP server — core Git works without either.",
    firstRunInstallCta: "Install DevCouncil & Manvi",
    welcomeGitViewsDetail: "Work, Mavi, Code, History, and Insights across 11 focused lenses.",
    welcomeLocalPrivacyDetail: "Explicit repository trust, Manvi policy checks, and local Lappi helpers.",
    dockSummary: "Nested splits, Browser pane, and persistent waylode-ptyd shells across view switches.",
    tasksFooterNote:
      "The DevMap code map adds code intelligence; Manvi provides policy and agent workflows. Configure either when you need it.",
    agentsInstallTitle: "Install DevCouncil & Manvi",
    agentsInstallCta: "Install DevCouncil & Manvi",
    agentsReadyNotice: "DevCouncil and Manvi are installed and ready.",
    analysisToolName: "DevCouncil (DevMap + Analysis)",
    analysisToolSummary:
      "Structural code map (DevMap) for Code → Map plus dcstore, dcverify, and dcgrep for Manvi.",
    policyToolName: "Manvi",
  },
  setupWizard: {
    codeMapTabSubtitle: "DevCouncil",
    componentsHeading: "DevCouncil components",
    quickInstallTitle: "Quick install — DevCouncil & Manvi",
    quickInstallDetail:
      "Install the DevCouncil Analysis suite (DevMap, dcstore, dcverify, dcgrep) and Manvi in one click.",
    quickInstallReady: "DevCouncil Analysis suite and Manvi are ready.",
    quickInstallCta: "Install DevCouncil & Manvi",
    codeMapCardTitle: "DevCouncil & DevMap",
    sourceNoClonePrefix:
      "You do not need a clone for standalone DevMap, DevCouncil's Analysis suite, or manvi",
    sourceCloneNote:
      "Clone below only if you want a local checkout (or the full DevCouncil Go host with Gusset beside it).",
    policyAnalysisNotePrefix:
      "Manvi's profile workbench and verification gates also use",
    terminalInstallFullLabel: "Terminal install (Full DevCouncil)",
  },
  maviEndDialog: {
    localEngineLabel: "Local / Manvi AI",
    localEngineHint: "Uses your configured Manvi or local loopback model server.",
  },
  workOverview: {
    blockedByPolicy: "Manvi blocked the last action.",
  },
  commitTypeHelperSettings: {
    heading: "Lappi",
    askLabel: "Ask Lappi on ambiguous commit types",
    askDescription:
      "Off by default. When the staged change has no clear type, the staged diff is sent to the local Lappi process on this computer, over a local socket. This is separate from AI commit-message generation, which has its own consent. Its answer can only pre-select the type in the draft you edit.",
    recordLabel: "Record Lappi caller data (local only)",
    recordDescription:
      "Off by default. Keeps counts about ambiguous drafts and the type you committed — never the patch or the message — in Lappi's held-out folder on this computer. Nothing is uploaded.",
    collectOffNotice: "LAPPI_COLLECT=0 is set, so nothing is recorded.",
  },
  terminalHostSettings: {
    inactivePrefix: "The terminal host",
    inactiveSuffix:
      " is not active for this session, so terminal sessions run inside Waylode and end when Waylode quits.",
    activePrefix: "Terminal sessions run in a separate host process",
    activeSuffix:
      ", so quitting Waylode — or Waylode crashing — does not end them. The next launch lists them, replays buffered output, and reconciles any that finished; quitting asks whether to stop them or leave them running.",
    idleMemoryPrefix:
      "Balanced (default) frees off-screen GPU contexts and repository caches when unfocused or hidden (Stage 1), then hibernates the idle window after 10 minutes while keeping shells and agent sessions alive in ",
    idleMemorySuffix:
      " (Stage 2). Off keeps the window resident; Aggressive sheds faster and hibernates under critical memory pressure.",
  },
  analysisSuitePanel: {
    heading: "DevCouncil components",
    checkFailureObject: "the DevCouncil components",
  },
  hygiene: {
    agentRulesSummary: "DevCouncil agent hygiene rules",
  },
  settingsMeta: {
    agentsSectionSummary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
    commitHelperCatalogLabel: "Lappi",
    externalToolsCatalogLabel: "DevMap and Manvi",
    externalToolsGroupLabel: "DevMap and Manvi",
    policyGroupLabel: "Manvi",
  },
  codeMapIntel: {
    noSymbolsIndexed: "No DevMap symbols indexed for this file yet.",
  },
  conflictEditor: {
    proposalsSummary: "Pure-ODB conflict proposals",
    proposalRefPlaceholder: "refs/waylode/proposals/…",
    buildButtonIdle: "Build resolved ODB tree",
    buildButtonBusy: "Building ODB tree…",
    resolvedTreePrefix: "Resolved ODB tree",
  },
  palette: {
    workspaceHint: "Search registered repositories; append ~ for TF-IDF name ranking",
    semanticRankingNote: "TF-IDF name ranking",
  },
  reflog: {
    headerPrefix: "HEAD's reflog",
    emptyTitle: "No reflog entries",
    emptyFilterTitle: "No reflog entries match",
    truncatedNotice:
      "Showing the 200 most recent reflog entries. Older reflog history may exist.",
    agentOpsTooltip: "Pre-write snapshots recorded under refs/waylode/ops",
    agentOpsEmptyHint:
      "Gated agent Git writes will record restorable ref snapshots under refs/waylode/ops.",
  },
  themeFiles: {
    importPrefix: "Save, Export and Copy JSON use the name above. Import supports ",
    primaryExtension: ".waylode-theme.json",
    legacyCompatibilityPrefix: " (and legacy ",
    legacyExtension: ".gitpulse-theme.json",
    importSuffix: ") and VS Code ",
  },
};

export const PRODUCT_COPY: Readonly<Record<TerminologyMode, ProductCopy>> = {
  plain: PLAIN_COPY,
  technical: TECHNICAL_COPY,
};

/** Returns the typed copy bundle for `mode` (defaults to `"plain"`). */
export function productCopy(mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE): ProductCopy {
  return PRODUCT_COPY[mode] ?? PLAIN_COPY;
}

/**
 * Technical proper nouns owned here so `sentenceCase.ts` can preserve their
 * casing without spelling regulated codenames outside this registry.
 */
export const TECHNICAL_PRODUCT_PROPER_NOUNS: readonly string[] = [
  "GitPulse",
  TECHNICAL_COPY.names.codeMap,
  TECHNICAL_COPY.names.analysisSuite,
  TECHNICAL_COPY.names.policy,
  TECHNICAL_COPY.names.commitTypeHelper,
  TECHNICAL_COPY.names.threads,
];

export function noSymbolDefinitionMessage(
  symbolName: string,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): string {
  const source = productCopy(mode).names.codeMap;
  return `No ${source} definition found for "${symbolName}".`;
}

export function symbolCallersTooltip(
  symbolName: string,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): string {
  const source = productCopy(mode).names.codeMapTitle;
  return `${source} callers / callees for ${symbolName}`;
}

export function outlineToggleTitle(
  symbolCount: number,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): string {
  const source = productCopy(mode).names.codeMap;
  return `Toggle ${source} symbol outline rail (${symbolCount} symbols)`;
}

export function analysisSuiteStatusChip(
  readyCount: number,
  totalCount: number,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): string {
  return mode === "technical"
    ? `${TECHNICAL_COPY.names.analysisSuite} ${readyCount}/${totalCount}`
    : `Code map ${readyCount}/${totalCount}`;
}

export function codeMapStatusChip(
  ready: boolean,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): string {
  return `${productCopy(mode).names.codeMapTitle} ${ready ? "Ready" : "Missing"}`;
}

export function policyStatusChip(
  ready: boolean,
  mode: TerminologyMode = DEFAULT_TERMINOLOGY_MODE,
): string {
  const label = mode === "technical" ? "manvi" : "Policy";
  return `${label} ${ready ? "Ready" : "Missing"}`;
}
