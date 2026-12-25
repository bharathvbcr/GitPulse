<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Starts a thread from a single elevated composer hero sitting on the calm
   * canvas. Inline triggers (`/`, `@`, `&`) complete commands, repository files,
   * and agents/models directly at the caret, while anchored popovers in the
   * card toolbar hold agent/model, target, and permission mode choices.
   */
  import { onMount, tick, untrack } from "svelte";
  import AtSign from "@lucide/svelte/icons/at-sign";
  import Check from "@lucide/svelte/icons/check";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import CircleCheck from "@lucide/svelte/icons/circle-check";
  import Laptop from "@lucide/svelte/icons/laptop";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import Paperclip from "@lucide/svelte/icons/paperclip";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Server from "@lucide/svelte/icons/server";
  import Slash from "@lucide/svelte/icons/slash";
  import TriangleAlert from "@lucide/svelte/icons/triangle-alert";
  import { MAVI_SSH_MODES, maviClient, type MaviModeId, type Probe } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import { maviPrefs } from "../../mavi/prefs.svelte";
  import {
    MAX_MAVI_ATTACHMENTS,
    attachmentDraftFromInfo,
    extractClipboardImageFiles,
    fallbackTitleForAttachments,
    formatAttachmentsForPlainPrompt,
    mergeAttachments,
    planPathAttachments,
    readBrowserFiles,
  } from "../../mavi/attachments";
  import type { MaviAttachmentDraft, MaviProjectCommand } from "../../mavi/types";
  import {
    agentSlashCommands,
    applyTriggerReplacement,
    buildAgentModelOptions,
    createProjectCommandLoader,
    createRepoFileTriggerLoader,
    detectTrigger,
    failedAgentCatalogLaunchers,
    filterAgentModels,
    filterRepoFiles,
    filterSlashCommands,
    formatAgentCatalogError,
    triggerOptionId,
    type AgentModelOption,
    type SlashCommandItem,
    type TriggerKind,
  } from "../../mavi/composerTriggers";
  import { listCustomLaunchers, type CustomLauncherProfile } from "../../settings/platformOps";
  import { isTauri } from "../../platform";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    maviNewThreadDraftKey,
    type MaviNewThreadDraft,
  } from "../../stores/composerDraftStore";
  import { agentDefaults, agentDefaultsStore, saveAgentDefaults } from "../../stores/agentDefaultsStore";
  import { EFFORT_LEVELS, effectiveMode, modelChoiceOf, type EffortLevel } from "../../terminal/agentDefaults";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { terminalLaunchRequests } from "../../terminal/launchRequests";
  import { listRepoFiles, peekRepoListing } from "../../files/repoListing";
  import { describeError } from "../../ui/copy/describeFailure";
  import { seedNewThread } from "../../mavi/newThreadSeed";
  import { planWorktree, slugFromMessage } from "../../mavi/worktreeStart";
  import { reportFailure } from "../../stores/mutationOutcome";
  import { worktreeSetupNotices } from "../../branches/types";
  import { toastStore } from "../../stores/toastStore";
  import { runningAgents, terminalSessions } from "../../terminal/sessionRegistry";
  import { displayName, isCaseInsensitiveFs, sameRepo } from "../../repos/paths";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { hostPlatform } from "../../stores/platformStore";
  import Checkbox from "../Checkbox.svelte";
  import LauncherIcon from "../LauncherIcon.svelte";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviModePicker from "./MaviModePicker.svelte";
  import MaviTriggerMenu from "./MaviTriggerMenu.svelte";

  let {
    onStarted,
    onSent,
    onCancel,
    onOpenCustomize,
    prefill = "",
    preferWorktree = false,
    initialAgent,
    initialModel,
    initialAttachments,
    dropActive = false,
  }: {
    onStarted: (key: string) => void;
    /** Called with the message once an agent has been given it. */
    onSent?: (message: string) => void;
    onCancel?: () => void;
    onOpenCustomize?: () => void;
    /** The start of the first message, from a request elsewhere in the app. */
    prefill?: string;
    preferWorktree?: boolean;
    initialAgent?: "claude" | "agy";
    initialModel?: string;
    initialAttachments?: readonly MaviAttachmentDraft[];
    dropActive?: boolean;
  } = $props();

  const uid = $props.id();

  const QUICK_PROMPTS = [
    "Explain how this repository is structured",
    "Find and fix failing tests",
    "Review uncommitted changes",
  ] as const;

  function seededMode(): MaviModeId {
    try {
      return (effectiveMode(agentDefaults().defaults, "claude") ?? "ask") as MaviModeId;
    } catch {
      return "ask";
    }
  }
  /**
   * What a thread can start: a Mavi thread run by Claude Code, Codex or a
   * custom ACP launcher, or an Antigravity session in the terminal dock.
   */
  type StartAgent = "claude" | "codex" | "acp" | "agy";

  function seededModelFor(kind: "claude" | "agy"): string {
    try {
      return modelChoiceOf(agentDefaults().defaults, kind).model ?? "";
    } catch {
      return "";
    }
  }

  let defaultClaudeModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "claude").model ?? "");
  let defaultCodexModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "codex").model ?? "");
  let defaultAgyModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "agy").model ?? "");

  const initialDraftKey = untrack(() => maviNewThreadDraftKey($currentRepoPath));
  const seed = untrack(() =>
    seedNewThread(prefill, initialAttachments, composerDraftStore.get<MaviNewThreadDraft>(initialDraftKey)),
  );
  const initialDraft = seed.draft;

  let agentChosen = Boolean(untrack(() => initialAgent) || initialDraft?.agent);
  let agent = $state<StartAgent>(
    untrack(() => initialAgent ?? initialDraft?.agent ?? maviPrefs.defaultAgent),
  );
  // Codex and ACP threads run only in a local worktree and take text alone;
  // an ACP launcher also brings its own model and its own permission prompts.
  let supportsSsh = $derived(agent === "claude");
  let supportsAttachments = $derived(agent === "claude" || agent === "agy");
  let hasModes = $derived(agent === "claude" || agent === "codex");

  let acpLaunchers = $state<CustomLauncherProfile[]>([]);
  let launcherId = $state<string | null>(null);
  let selectedAcpLauncher = $derived(
    agent === "acp" ? (acpLaunchers.find((profile) => profile.id === launcherId) ?? null) : null,
  );
  async function loadAcpLaunchers() {
    try {
      acpLaunchers = (await listCustomLaunchers()).filter((profile) => profile.mode === "acp");
    } catch {
      acpLaunchers = [];
    }
  }
  let agentLabel = $derived(
    agent === "agy"
      ? "Antigravity"
      : agent === "codex"
        ? "Codex"
        : agent === "acp"
          ? (selectedAcpLauncher?.label ?? "ACP")
          : "Claude Code",
  );
  $effect(() => {
    const pref = maviPrefs.defaultAgent;
    if (!initialAgent && !agentChosen) {
      agent = pref;
      if (pref === "agy" && untrack(() => where) === "ssh") where = "local";
    }
  });

  let where = $state<"local" | "ssh">(
    // Antigravity runs only here, whatever target the kept draft had.
    untrack(() => (initialAgent === "agy" ? "local" : (initialDraft?.where ?? "local"))),
  );
  let host = $state(initialDraft?.host ?? "");
  let dir = $state(initialDraft?.dir ?? "~/");
  let hosts = $state<string[]>([]);
  let probe = $state<Probe | null>(null);
  let probing = $state(false);
  let mode = $state<MaviModeId>(initialDraft?.mode ?? seededMode());
  let acknowledged = $state(false);
  // A remote thread offers only the remote modes (spec 004 T-06): moving to
  // ssh with an unattended mode chosen falls back to Ask first, and drops a
  // bypass acknowledgement given for this Mac.
  // The mode picker offers only the remote modes while `where` is ssh, so the
  // one way to hold a refused mode over ssh is this move.
  function chooseSsh() {
    where = "ssh";
    if (!MAVI_SSH_MODES.includes(mode)) {
      mode = "ask";
      acknowledged = false;
    }
  }
  let model = $state(
    untrack(
      () =>
        initialModel ??
        initialDraft?.model ??
        seededModelFor(initialAgent ?? initialDraft?.agent ?? maviPrefs.defaultAgent),
    ),
  );
  /** Empty means the agent's own default. Only Claude Code threads take one. */
  let effort = $state<EffortLevel | "">(initialDraft?.effort ?? "");
  let applyAgyModelAsDefault = $state(true);
  let message = $state(seed.message);
  let attachments = $state<MaviAttachmentDraft[]>(seed.attachments);
  /** Said until the message is sent, cleared or belongs to another repository. */
  let joinedDraft = $state(seed.joined);
  let caret = $state(untrack(() => message.length));
  let promptEl: HTMLTextAreaElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  let dragDepth = 0;
  let localDragOver = $state(false);

  // Toolbar popovers (one open at a time)
  type ToolbarPopover = "agent" | "target" | null;
  let openPopover = $state<ToolbarPopover>(null);
  let agentTriggerEl: HTMLButtonElement | undefined = $state();
  let targetTriggerEl: HTMLButtonElement | undefined = $state();

  function popoverConfig(kind: Exclude<ToolbarPopover, null>, anchorEl: HTMLElement | undefined): PopoverOptions {
    return {
      anchor: { kind: "element", element: anchorEl, gap: 6, align: "start" },
      inset: 8,
      dismiss: {
        inside: `[data-mavi-start-pop="${uid}-${kind}"]`,
        escape: "capture",
        resize: true,
      },
      dialogKeyboard: { initialFocus: (panel) => panel.querySelector<HTMLElement>('[aria-pressed="true"]') },
      onDismiss: (reason) => {
        if (openPopover === kind) openPopover = null;
        if (reason === "escape") restoreFocusTo(anchorEl);
      },
    };
  }

  function togglePopover(kind: Exclude<ToolbarPopover, null>) {
    openPopover = openPopover === kind ? null : kind;
    if (openPopover === "agent") {
      ensureAgentCatalogs();
      void loadAcpLaunchers();
    }
  }

  // Trigger menu state (`/`, `@`, `&`)
  let triggerSuppressed = $state(false);
  let selectedIndex = $state(0);
  let lastTriggerSignature = "";

  let repoFiles = $state<readonly string[]>([]);
  let repoFilesLoading = $state(false);
  let repoFilesError = $state<string | null>(null);

  const repoFileLoader = createRepoFileTriggerLoader({
    list: listRepoFiles,
    peek: peekRepoListing,
    describeError: (err) => describeError(err, "files"),
    onChange: (state) => {
      repoFiles = state.files;
      repoFilesLoading = state.loading;
      repoFilesError = state.error;
    },
  });

  let projectCommands = $state<readonly MaviProjectCommand[]>([]);
  let projectCommandsError = $state<string | null>(null);
  const syncProjectCommands = createProjectCommandLoader({
    list: maviClient.listCommands,
    describeError: (err) => describeError(err, "mavi-commands"),
    onChange: (state) => {
      projectCommands = state.commands;
      projectCommandsError = state.error;
    },
  });

  function ensureRepoFiles() {
    repoFileLoader.ensure($currentRepoPath);
  }

  function retryRepoFiles() {
    repoFileLoader.retry($currentRepoPath);
  }

  let requestedCatalogs = false;
  function ensureAgentCatalogs() {
    if (requestedCatalogs) return;
    requestedCatalogs = true;
    void loadAgentModels("claude");
    void loadAgentModels("agy");
  }

  function retryAgentCatalogs() {
    const failed = failedAgentCatalogLaunchers({ claude: claudeCatalogState, agy: agyCatalogState });
    const targets = failed.length > 0 ? failed : (["claude", "agy"] as const);
    for (const launcher of targets) {
      void loadAgentModels(launcher, true);
    }
  }

  // Codex's list is asked for only once Codex is the agent: it is not part
  // of the `&` menu, whose two lists load together above.
  let requestedCodexCatalog = false;
  $effect(() => {
    if (agent !== "codex" || requestedCodexCatalog) return;
    requestedCodexCatalog = true;
    void loadAgentModels("codex");
  });

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
  let codexCatalogState = $derived($agentModelCatalogs.codex);
  let agyCatalogState = $derived($agentModelCatalogs.agy);
  let claudeCatalogModels = $derived(
    claudeCatalogState?.status === "ready"
      ? claudeCatalogState.catalog.models
      : claudeCatalogState?.previous?.models ?? [],
  );
  let agyCatalogModels = $derived(
    agyCatalogState?.status === "ready"
      ? agyCatalogState.catalog.models
      : agyCatalogState?.previous?.models ?? [],
  );
  let modelsLoading = $derived(
    claudeCatalogState?.status === "loading" || agyCatalogState?.status === "loading",
  );
  let modelsError = $derived(
    formatAgentCatalogError({ claude: claudeCatalogState, agy: agyCatalogState }),
  );
  let codexCatalogModels = $derived(
    codexCatalogState?.status === "ready"
      ? codexCatalogState.catalog.models
      : codexCatalogState?.previous?.models ?? [],
  );
  let activeCatalogState = $derived(
    agent === "claude"
      ? claudeCatalogState
      : agent === "codex"
        ? codexCatalogState
        : agent === "agy"
          ? agyCatalogState
          : undefined,
  );
  let activeCatalogLoading = $derived(activeCatalogState?.status === "loading");
  let activeCatalogError = $derived(
    activeCatalogState?.status === "failed" ? activeCatalogState.message : null,
  );

  function refreshActiveCatalog() {
    if (agent !== "acp") void loadAgentModels(agent, true);
  }

  let rawTrigger = $derived(detectTrigger(message, caret));
  $effect(() => {
    const sig = rawTrigger ? `${rawTrigger.kind}:${rawTrigger.start}:${rawTrigger.query}` : "";
    if (sig !== lastTriggerSignature) {
      lastTriggerSignature = sig;
      triggerSuppressed = false;
      selectedIndex = 0;
    }
  });

  let activeTrigger = $derived(triggerSuppressed ? null : rawTrigger);
  $effect(() => {
    repoFileLoader.syncRepo($currentRepoPath);
    if (!activeTrigger) return;
    if (activeTrigger.kind === "@") ensureRepoFiles();
    else if (activeTrigger.kind === "&") ensureAgentCatalogs();
  });

  let agentCommands = $derived(agentSlashCommands(projectCommands, null));
  // The agent reads a command only at the start of a message.
  let leadingSlash = $derived(activeTrigger?.kind === "/" && !message.slice(0, activeTrigger.start).trim());
  let commandRoot = $derived(agent === "claude" && where === "local" ? $currentRepoPath : null);
  $effect(() => {
    void syncProjectCommands(commandRoot, leadingSlash);
  });
  let slashCommands = $derived(
    activeTrigger?.kind === "/"
      ? filterSlashCommands(
          activeTrigger.query,
          { inThread: false, working: false },
          leadingSlash ? agentCommands : [],
        )
      : [],
  );
  let matchedFiles = $derived(
    activeTrigger?.kind === "@" ? filterRepoFiles(repoFiles, activeTrigger.query) : [],
  );
  let allAgentModels = $derived(
    buildAgentModelOptions({ claude: claudeCatalogModels, agy: agyCatalogModels }),
  );
  let matchedAgentModels = $derived(
    activeTrigger?.kind === "&" ? filterAgentModels(allAgentModels, activeTrigger.query) : [],
  );

  let menuCount = $derived(
    activeTrigger?.kind === "/"
      ? slashCommands.length
      : activeTrigger?.kind === "@"
        ? matchedFiles.length
        : activeTrigger?.kind === "&"
          ? matchedAgentModels.length
          : 0,
  );
  let activeMenuIndex = $derived(menuCount > 0 ? Math.min(selectedIndex, menuCount - 1) : 0);
  // The message box is a combobox only while the menu is open: at any other time it is a
  // plain multi-line text box, and is announced as one.
  const triggerListId = `${uid}-trigger`;

  let pickerModelsForActiveAgent = $derived(
    agent === "codex"
      ? codexCatalogModels.map((entry) => ({
          id: `codex:${entry.id}`,
          model: entry.id,
          label: entry.label?.trim() || entry.id,
        }))
      : allAgentModels.filter((opt) => opt.agent === agent && !opt.isAgentDefault),
  );

  /** A live thread already works in this repository: the host allows one per worktree. */
  let busyHere = $derived(
    !!$currentRepoPath &&
      maviStore.records.some((r) => {
        if (r.target.kind !== "local") return false;
        const phase = maviStore.summaryOf(r)?.phase;
        return !!phase && phase !== "ended" && r.target.root.replace(/[\\/]+$/, "") === $currentRepoPath!.replace(/[\\/]+$/, "");
      }),
  );
  /** Agent terminals already working in this checkout (their edits are not this thread's). */
  let terminalAgentsHere = $derived(
    $currentRepoPath
      ? runningAgents($terminalSessions).filter((record) =>
          sameRepo(record.checkout ?? record.repoPath, $currentRepoPath!, { caseInsensitive: isCaseInsensitiveFs() }),
        ).length
      : 0,
  );
  let newWorktree = $state(untrack(() => (preferWorktree ? true : (initialDraft?.newWorktree ?? false))));
  $effect(() => {
    if (busyHere) newWorktree = true;
  });

  const draftKey = $derived(maviNewThreadDraftKey($currentRepoPath));
  let hydratedDraftKey = initialDraftKey;

  $effect(() => {
    const key = draftKey;
    if (key === hydratedDraftKey) return;
    hydratedDraftKey = key;
    joinedDraft = false;
    const saved = composerDraftStore.get<MaviNewThreadDraft>(key);
    if (saved && saved.kind === "mavi-new-thread") {
      message = saved.message;
      where = saved.where;
      host = saved.host;
      dir = saved.dir;
      newWorktree = saved.newWorktree || untrack(() => busyHere);
      attachments = [...saved.attachments];
      if (saved.agent) {
        agentChosen = true;
        agent = saved.agent;
      }
      if (saved.model !== undefined) model = saved.model;
      effort = saved.effort ?? "";
      if (saved.mode) mode = saved.mode;
      caret = saved.message.length;
    } else {
      message = "";
      where = "local";
      host = "";
      dir = "~/";
      newWorktree = untrack(() => preferWorktree || busyHere);
      attachments = [];
      caret = 0;
    }
  });

  function hasUnsavedDraft(): boolean {
    return message.trim().length > 0 || attachments.length > 0;
  }

  function hasPersistableDraft(): boolean {
    return (
      message.length > 0 ||
      attachments.length > 0 ||
      where === "ssh" ||
      host.trim().length > 0 ||
      (dir.trim().length > 0 && dir !== "~/") ||
      newWorktree !== preferWorktree
    );
  }

  function clearDraft(): void {
    composerDraftStore.delete(draftKey);
  }

  $effect(() => {
    const key = draftKey;
    if (hydratedDraftKey !== key) return;
    if (hasPersistableDraft()) {
      composerDraftStore.set(key, {
        kind: "mavi-new-thread",
        message,
        where,
        host,
        dir,
        newWorktree,
        // A draft remembers Claude Code or Antigravity; a Codex or ACP choice
        // (and its model) is made again when the draft is picked up.
        agent: agent === "claude" || agent === "agy" ? agent : undefined,
        model: agent === "claude" || agent === "agy" ? model : undefined,
        effort: agent === "claude" && effort ? effort : undefined,
        mode,
        attachments: [...attachments],
      });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  async function handleCancel() {
    const ok = await confirmDiscardDraft({
      dirty: hasUnsavedDraft(),
      title: "Discard Mavi draft?",
      message: "Your unsaved prompt and attachments will be discarded.",
      confirmLabel: "Discard draft",
    });
    if (!ok) return;
    clearDraft();
    message = "";
    attachments = [];
    caret = 0;
    onCancel?.();
  }

  let starting = $state(false);
  let error = $state<string | null>(null);

  function fit() {
    if (!promptEl) return;
    promptEl.style.height = "auto";
    promptEl.style.height = `${Math.max(112, Math.min(promptEl.scrollHeight, 240))}px`;
  }

  function syncCaret() {
    caret = promptEl?.selectionStart ?? message.length;
  }

  onMount(() => {
    void maviClient.sshHosts().then((list) => (hosts = list)).catch(() => (hosts = []));
    void loadAcpLaunchers();
    if (message) fit();
    if (typeof document !== "undefined" && !document.querySelector("[data-dialog-scrim]")) {
      promptEl?.focus();
    }
  });

  function defaultModelFor(kind: StartAgent): string {
    if (kind === "claude") return defaultClaudeModel;
    if (kind === "codex") return defaultCodexModel;
    if (kind === "agy") return defaultAgyModel;
    return "";
  }
  let defaultForAgent = $derived(defaultModelFor(agent));
  let modelOverridden = $derived(model.trim() !== defaultForAgent);
  let agyModelDiffersFromDefault = $derived(agent === "agy" && model.trim() !== defaultAgyModel);
  let agyHasInMemoryImage = $derived(
    agent === "agy" && attachments.some((a) => a.kind === "image" && !a.path),
  );
  let sendKeyLabel = $derived(
    maviPrefs.sendKey === "enter" ? "↵" : shortcutTextLabel("⌘↵", $hostPlatform.os),
  );
  let probeOk = $derived(probe?.kind === "ok" || probe?.kind === "not_a_repo");
  let ready = $derived(
    (message.trim().length > 0 || attachments.length > 0) &&
      (agent === "agy"
        ? !!$currentRepoPath
        : (!hasModes || mode !== "bypass" || acknowledged) &&
          (supportsAttachments || attachments.length === 0) &&
          (agent !== "acp" || !!selectedAcpLauncher) &&
          (where === "local" || !supportsSsh
            ? !!$currentRepoPath
            : host.trim().length > 0 && dir.trim().length > 0 && probeOk)),
  );

  $effect(() => {
    // A changed host or directory needs a new check.
    void host;
    void dir;
    probe = null;
  });

  async function applyReplacement(replacement: string) {
    if (!activeTrigger) return;
    const next = applyTriggerReplacement(message, activeTrigger, replacement);
    message = next.text;
    caret = next.caret;
    triggerSuppressed = false;
    selectedIndex = 0;
    await tick();
    fit();
    promptEl?.focus();
    promptEl?.setSelectionRange(next.caret, next.caret);
  }

  async function selectCommand(cmd: SlashCommandItem) {
    if (cmd.id === "clear") {
      message = "";
      caret = 0;
      triggerSuppressed = false;
      await tick();
      fit();
      promptEl?.focus();
      return;
    }
    if (cmd.id === "customize") {
      await applyReplacement("");
      onOpenCustomize?.();
      return;
    }
    if (cmd.id === "attach") {
      await applyReplacement("");
      if (!supportsAttachments) {
        toastStore.info(`${agentLabel} threads take text only.`);
        return;
      }
      void pickFiles();
      return;
    }
    if (cmd.id === "worktree") {
      await applyReplacement("");
      if (busyHere) {
        newWorktree = true;
        toastStore.info("Another Mavi thread is working in this repository, so a new worktree is required.");
      } else {
        newWorktree = !newWorktree;
      }
      return;
    }
    if (cmd.kind !== "action") {
      await applyReplacement(cmd.insertText ?? "");
    }
  }

  async function selectFile(path: string) {
    await applyReplacement(`@${path} `);
  }

  async function selectAgentModel(opt: AgentModelOption) {
    agentChosen = true;
    agent = opt.agent;
    model = opt.model ?? (opt.agent === "claude" ? defaultClaudeModel : defaultAgyModel);
    if (opt.agent === "agy") {
      where = "local";
      acknowledged = false;
    }
    await applyReplacement("");
  }

  async function insertTrigger(char: TriggerKind) {
    openPopover = null;
    const pos = promptEl?.selectionStart ?? message.length;
    const endPos = promptEl?.selectionEnd ?? pos;
    const prevChar = pos > 0 ? message.charAt(pos - 1) : "";
    const needsSpace = prevChar !== "" && !/\s/.test(prevChar);
    const inserted = needsSpace ? ` ${char}` : char;
    message = `${message.slice(0, pos)}${inserted}${message.slice(endPos)}`;
    const nextCaret = pos + inserted.length;
    caret = nextCaret;
    triggerSuppressed = false;
    selectedIndex = 0;
    await tick();
    fit();
    promptEl?.focus();
    promptEl?.setSelectionRange(nextCaret, nextCaret);
  }

  async function pickQuickPrompt(prompt: string) {
    message = prompt;
    caret = prompt.length;
    await tick();
    fit();
    promptEl?.focus();
  }

  function switchAgent(nextAgent: StartAgent, nextLauncherId: string | null = null) {
    if (agent === nextAgent && (nextAgent !== "acp" || launcherId === nextLauncherId)) return;
    agentChosen = true;
    agent = nextAgent;
    launcherId = nextAgent === "acp" ? nextLauncherId : null;
    model = defaultModelFor(nextAgent);
    if (nextAgent !== "claude") where = "local";
    acknowledged = false;
  }

  async function check() {
    probing = true;
    error = null;
    try {
      probe = await maviClient.sshProbe(host.trim(), dir.trim());
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      probing = false;
    }
  }

  async function persistAgyModelDefault(nextModel: string) {
    const currentDefaults = agentDefaults().defaults;
    const nextModels = { ...(currentDefaults.models ?? {}) };
    const trimmed = nextModel.trim();
    if (trimmed) {
      nextModels.agy = { ...(nextModels.agy ?? {}), model: trimmed };
    } else {
      const existingAgy = { ...(nextModels.agy ?? {}) };
      delete existingAgy.model;
      if (Object.keys(existingAgy).length > 0) nextModels.agy = existingAgy;
      else delete nextModels.agy;
    }
    await saveAgentDefaults({
      ...currentDefaults,
      models: nextModels,
    });
  }

  function mergeIncomingAttachments(incoming: readonly MaviAttachmentDraft[], preSkipped = 0) {
    if (incoming.length === 0) {
      if (preSkipped > 0) {
        toastStore.warning(`Attached up to ${MAX_MAVI_ATTACHMENTS} files (${preSkipped} skipped).`);
      }
      return;
    }
    const { items, dropped } = mergeAttachments(attachments, incoming);
    attachments = items;
    const totalSkipped = preSkipped + dropped;
    if (totalSkipped > 0) {
      toastStore.warning(`Attached up to ${MAX_MAVI_ATTACHMENTS} files (${totalSkipped} skipped).`);
    }
  }

  export async function attachPaths(paths: readonly string[]): Promise<void> {
    if (paths.length === 0) return;
    const { toInspect, skipped } = planPathAttachments(attachments, paths);
    if (toInspect.length === 0) {
      if (skipped > 0) {
        toastStore.warning(`Attached up to ${MAX_MAVI_ATTACHMENTS} files (${skipped} skipped).`);
      }
      return;
    }
    try {
      const inspected = await maviClient.inspectAttachments(toInspect);
      mergeIncomingAttachments(
        inspected.map((info) => attachmentDraftFromInfo(info, $currentRepoPath)),
        skipped,
      );
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  export async function attachFiles(files: FileList | readonly File[]): Promise<void> {
    try {
      const drafts = await readBrowserFiles(files);
      mergeIncomingAttachments(drafts);
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function pickFiles() {
    if (isTauri()) {
      try {
        const picked = await maviClient.pickFiles($currentRepoPath);
        if (picked.length === 0) return;
        mergeIncomingAttachments(picked.map((info) => attachmentDraftFromInfo(info, $currentRepoPath)));
      } catch (e) {
        toastStore.warning(`Couldn't pick files: ${e instanceof Error ? e.message : String(e)}`);
      }
    } else {
      fileInputEl?.click();
    }
  }

  function handleFileInputChange(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    if (input.files && input.files.length > 0) {
      void attachFiles(input.files);
    }
    input.value = "";
  }

  function removeAttachment(id: string) {
    attachments = attachments.filter((a) => a.id !== id);
  }

  function hasAcceptedDrag(event: DragEvent): boolean {
    if (terminalDropZones.currentInAppDrag()) return true;
    const types = event.dataTransfer?.types;
    if (!types) return false;
    return types.includes("application/x-waylode-filepath") || types.includes("Files");
  }

  function handleDragEnter(event: DragEvent) {
    if (!hasAcceptedDrag(event)) return;
    event.preventDefault();
    dragDepth += 1;
    localDragOver = true;
  }

  function handleDragOver(event: DragEvent) {
    if (!hasAcceptedDrag(event)) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
    localDragOver = true;
  }

  function resetDrag() {
    dragDepth = 0;
    localDragOver = false;
  }

  function handleDragLeave() {
    if (!localDragOver && dragDepth === 0) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) localDragOver = false;
  }

  function handleDrop(event: DragEvent) {
    const inApp = terminalDropZones.currentInAppDrag();
    const transferred = event.dataTransfer?.getData("application/x-waylode-filepath")?.trim();
    const files = event.dataTransfer?.files;
    const paths = inApp?.paths ?? (transferred ? [transferred] : []);
    const hasFiles = Boolean(files && files.length > 0);
    if (paths.length === 0 && !hasFiles) {
      dragDepth = 0;
      localDragOver = false;
      return;
    }
    event.preventDefault();
    dragDepth = 0;
    localDragOver = false;
    if (paths.length > 0) {
      terminalDropZones.endInAppDrag();
      void attachPaths(paths);
    } else if (files && files.length > 0) {
      void attachFiles(files);
    }
  }

  function handlePaste(event: ClipboardEvent) {
    const images = extractClipboardImageFiles(event.clipboardData);
    if (images.length === 0) return;
    event.preventDefault();
    void attachFiles(images);
  }

  async function start() {
    if (!ready || starting) return;
    starting = true;
    error = null;
    try {
      const finalMessage = message.trim();
      if (agent === "agy") {
        let repoPath = $currentRepoPath;
        if (!repoPath) return;
        if (agyModelDiffersFromDefault && applyAgyModelAsDefault) {
          await persistAgyModelDefault(model);
        }
        if (newWorktree) {
          repoPath = await createWorktree(repoPath);
          if (!repoPath) return;
          await repoStore.trustRepo(repoPath);
          await repoStore.openRepo(repoPath, { activate: true });
        }
        const launchPrompt = formatAttachmentsForPlainPrompt(finalMessage, attachments, repoPath);
        const opened = terminalLaunchRequests.request(repoPath, "agy", launchPrompt);
        repoStore.setTerminalOpen(true);
        await opened;
        onSent?.(finalMessage);
        clearDraft();
        message = "";
        attachments = [];
        caret = 0;
        onCancel?.();
        return;
      }

      let repoPath = $currentRepoPath;
      const local = where === "local" || !supportsSsh;
      if (local && newWorktree && repoPath) {
        repoPath = await createWorktree(repoPath);
        if (!repoPath) return;
      }
      // An ACP launcher is not held to a Mavi mode: it starts as Ask, the
      // mode in which every request the agent makes is shown.
      const startMode: MaviModeId = hasModes ? mode : "ask";
      const key = await maviStore.create({
        target: local
          ? { kind: "local", repoPath: repoPath! }
          : { kind: "ssh", host: host.trim(), dir: dir.trim() },
        backend: agent,
        ...(selectedAcpLauncher ? { launcherId: selectedAcpLauncher.id } : {}),
        mode: startMode,
        acknowledged: startMode === "bypass" ? acknowledged : false,
        model: agent === "acp" ? undefined : model.trim() || undefined,
        effort: agent === "claude" && effort ? effort : undefined,
        firstMessage: finalMessage,
        onFirstMessageSent: () => onSent?.(finalMessage),
        attachments: attachments.length > 0 ? [...attachments] : undefined,
      });
      clearDraft();
      onStarted(key);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      starting = false;
    }
  }

  /** Creates the sibling worktree; its path, or null after saying why not. */
  async function createWorktree(repo: string): Promise<string | null> {
    const plan = planWorktree(repo, slugFromMessage(message || fallbackTitleForAttachments(attachments)));
    if (!plan) {
      error = "Couldn't work out where to put a sibling worktree for this repository.";
      return null;
    }
    const outcome = await repoStore.addWorktree(
      {
        targetPath: plan.path,
        newBranch: plan.branch,
        startPoint: null,
        detach: false,
        cowCaches: true,
        runHooks: false,
        zeroCopyDevmap: false,
        seedDevmap: true,
        sparsePaths: null,
      },
      repoStore.captureTarget() ?? undefined,
      true,
    );
    if (!outcome.ok) {
      if (outcome.refused) reportFailure(outcome, "Couldn't create the worktree");
      else error = `Couldn't create the worktree: ${outcome.error ?? "it did not complete."}`;
      return null;
    }
    for (const notice of worktreeSetupNotices(outcome.output ?? {}, "create")) toastStore.warning(notice);
    return outcome.output?.path ?? plan.path;
  }

  function onKeydown(event: KeyboardEvent) {
    // keyCode 229 is the Enter that confirms an IME composition in WebKit.
    if (event.isComposing || event.keyCode === 229) return;

    if (activeTrigger) {
      if (event.key === "ArrowDown" && menuCount > 0) {
        event.preventDefault();
        selectedIndex = (activeMenuIndex + 1) % menuCount;
        return;
      }
      if (event.key === "ArrowUp" && menuCount > 0) {
        event.preventDefault();
        selectedIndex = (activeMenuIndex - 1 + menuCount) % menuCount;
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        triggerSuppressed = true;
        return;
      }
      if ((event.key === "Tab" || (event.key === "Enter" && !event.shiftKey)) && menuCount > 0) {
        event.preventDefault();
        if (activeTrigger.kind === "/") {
          const cmd = slashCommands[activeMenuIndex];
          if (cmd) void selectCommand(cmd);
        } else if (activeTrigger.kind === "@") {
          const file = matchedFiles[activeMenuIndex];
          if (file) void selectFile(file);
        } else {
          const opt = matchedAgentModels[activeMenuIndex];
          if (opt) void selectAgentModel(opt);
        }
        return;
      }
    }

    if (maviPrefs.sendKey === "enter") {
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        void start();
      }
    } else if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      void start();
    }
  }
</script>

<svelte:window ondragend={resetDrag} ondrop={resetDrag} onblur={resetDrag} />

<form
  class="mavi-start-shell w-full flex flex-col items-center gap-3.5"
  onsubmit={(e) => {
    e.preventDefault();
    void start();
  }}
  aria-label="New Mavi thread"
>
  <!-- Justified: HTML5 drag-and-drop dropzone on the new-thread composer card; interactive controls sit inside. -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="mavi-hero gp-card relative w-full rounded-2xl"
    class:mavi-hero-drop={dropActive || localDragOver}
    ondragenter={handleDragEnter}
    ondragover={handleDragOver}
    ondragleave={handleDragLeave}
    ondrop={handleDrop}
  >
    <MaviTriggerMenu
      trigger={activeTrigger}
      listboxId={triggerListId}
      placement="below"
      commands={slashCommands}
      commandsError={leadingSlash ? projectCommandsError : null}
      files={matchedFiles}
      filesLoading={repoFilesLoading}
      filesError={repoFilesError}
      agentModels={matchedAgentModels}
      {modelsLoading}
      {modelsError}
      selectedIndex={activeMenuIndex}
      onSelectCommand={(cmd) => void selectCommand(cmd)}
      onSelectFile={(path) => void selectFile(path)}
      onSelectAgentModel={(opt) => void selectAgentModel(opt)}
      onRetryFiles={retryRepoFiles}
      onRetryModels={retryAgentCatalogs}
      onHoverIndex={(idx) => (selectedIndex = idx)}
      onClose={() => (triggerSuppressed = true)}
    />

    {#if localDragOver && !dropActive}
      <div class="mavi-drop-cue text-micro text-accent font-medium mb-2" aria-hidden="true">
        Drop files to attach
      </div>
    {/if}

    {#if attachments.length > 0}
      <div class="pb-2.5">
        <MaviAttachmentBar {attachments} root={$currentRepoPath} onRemove={removeAttachment} />
      </div>
    {/if}

    <input
      bind:this={fileInputEl}
      type="file"
      multiple
      class="hidden"
      aria-hidden="true"
      tabindex="-1"
      onchange={handleFileInputChange}
    />

    <textarea
      bind:this={promptEl}
      bind:value={message}
      rows="4"
      class="mavi-hero-input text-sm text-textPrimary leading-relaxed"
      placeholder="Ask for a change…  / commands · @ files · & agents"
      aria-label="First message"
      role={activeTrigger ? "combobox" : undefined}
      aria-haspopup={activeTrigger ? "listbox" : undefined}
      aria-autocomplete={activeTrigger ? "list" : undefined}
      aria-expanded={activeTrigger ? true : undefined}
      aria-controls={activeTrigger ? triggerListId : undefined}
      aria-activedescendant={activeTrigger && menuCount > 0 ? triggerOptionId(triggerListId, activeMenuIndex) : undefined}
      oninput={() => {
        fit();
        syncCaret();
      }}
      onclick={syncCaret}
      onkeyup={syncCaret}
      onselect={syncCaret}
      onpaste={handlePaste}
      onblur={() => (triggerSuppressed = true)}
      onkeydown={onKeydown}
    ></textarea>

    <div class="mavi-hero-bar flex flex-wrap items-center justify-between gap-2 pt-2">
      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
        <!-- Agent & Model pill -->
        <div class="relative" data-mavi-start-pop={`${uid}-agent`}>
          <button
            type="button"
            bind:this={agentTriggerEl}
            class="gp-chip cursor-pointer px-2.5 py-1 text-xs gap-1.5"
            data-tone="neutral"
            aria-expanded={openPopover === "agent"}
            aria-haspopup="dialog"
            data-testid="mavi-start-agent-pill"
            onclick={() => togglePopover("agent")}
          >
            <LauncherIcon kind={agent === "acp" ? "shell" : agent} size={13} />
            <span class="font-medium text-textPrimary">{agentLabel}</span>
            {#if agent !== "acp"}
              <span class="text-textMuted font-mono truncate">{model.trim() || "Default"}</span>
            {/if}
            {#if agent === "claude" && effort}
              <span class="text-textMuted shrink-0">· {effort} effort</span>
            {/if}
            <ChevronDown size={11} class="text-textMuted" aria-hidden="true" />
          </button>

          {#if openPopover === "agent"}
            <div
              use:portal={"body"}
              use:popover={popoverConfig("agent", agentTriggerEl)}
              in:popupEnter
              out:popoverExit
              data-mavi-start-pop={`${uid}-agent`}
              class="mavi-start-popover fixed gp-menu w-72"
              style:z-index={LAYERS.MENU}
              role="dialog"
              aria-label="Agent and model"
            >
              <div class="p-2.5 flex flex-col gap-2.5">
                <div class="gp-segmented w-full" data-size="sm" role="group" aria-label="Agent">
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1.5"
                    data-active={agent === "claude"}
                    aria-pressed={agent === "claude"}
                    onclick={() => switchAgent("claude")}
                  >
                    <LauncherIcon kind="claude" size={12} />
                    <span>Claude Code</span>
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1.5"
                    data-active={agent === "codex"}
                    aria-pressed={agent === "codex"}
                    data-testid="mavi-start-agent-codex"
                    onclick={() => switchAgent("codex")}
                  >
                    <LauncherIcon kind="codex" size={12} />
                    <span>Codex</span>
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1.5"
                    data-active={agent === "agy"}
                    aria-pressed={agent === "agy"}
                    onclick={() => switchAgent("agy")}
                  >
                    <LauncherIcon kind="agy" size={12} />
                    <span>Antigravity</span>
                  </button>
                </div>

                {#if acpLaunchers.length > 0}
                  <div class="flex flex-col gap-0.5">
                    <span class="gp-label px-1">ACP launchers</span>
                    {#each acpLaunchers as profile (profile.id)}
                      <button
                        type="button"
                        class="gp-menu-item justify-between"
                        class:bg-surfaceHover={selectedAcpLauncher?.id === profile.id}
                        aria-pressed={selectedAcpLauncher?.id === profile.id}
                        onclick={() => {
                          switchAgent("acp", profile.id);
                          openPopover = null;
                          restoreFocusTo(agentTriggerEl);
                        }}
                      >
                        <span class="min-w-0 flex-1 inline-flex items-center gap-1.5">
                          <LauncherIcon kind="shell" size={12} />
                          <span class="truncate text-xs text-textPrimary">{profile.label}</span>
                          <span class="truncate text-micro font-mono text-textMuted">{profile.binary}</span>
                        </span>
                        {#if selectedAcpLauncher?.id === profile.id}
                          <Check size={12} class="text-accent shrink-0" aria-hidden="true" />
                        {/if}
                      </button>
                    {/each}
                  </div>
                {/if}

                {#if agent !== "acp"}
                  <div class="flex items-center justify-between gap-2 px-1">
                    <span class="gp-label">Models</span>
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      disabled={activeCatalogLoading}
                      aria-label="Refresh models"
                      title="Refresh model list"
                      onclick={refreshActiveCatalog}
                    >
                      <RefreshCw size={11} class={activeCatalogLoading ? "animate-spin" : ""} aria-hidden="true" />
                      <span>Refresh</span>
                    </button>
                  </div>

                  <div class="flex flex-col gap-0.5 max-h-48 overflow-y-auto">
                    <button
                      type="button"
                      class="gp-menu-item justify-between"
                      class:bg-surfaceHover={!model.trim()}
                      onclick={() => {
                        agentChosen = true;
                        model = "";
                        openPopover = null;
                        restoreFocusTo(agentTriggerEl);
                      }}
                    >
                      <span class="text-xs text-textPrimary">Default</span>
                      {#if !model.trim()}<Check size={12} class="text-accent shrink-0" aria-hidden="true" />{/if}
                    </button>

                    {#if activeCatalogLoading && pickerModelsForActiveAgent.length === 0}
                      <div class="flex items-center gap-1.5 px-2.5 py-1.5 text-micro text-textMuted">
                        <LoaderCircle size={11} class="animate-spin shrink-0" aria-hidden="true" />
                        <span>Loading models…</span>
                      </div>
                    {:else if activeCatalogError && pickerModelsForActiveAgent.length === 0}
                      <p role="alert" class="px-2.5 py-1.5 text-micro text-warn leading-snug">{activeCatalogError}</p>
                    {:else if pickerModelsForActiveAgent.length === 0}
                      <p class="px-2.5 py-1.5 text-micro text-textMuted">No models listed.</p>
                    {/if}

                    {#each pickerModelsForActiveAgent as opt (opt.id)}
                      <button
                        type="button"
                        class="gp-menu-item justify-between"
                        class:bg-surfaceHover={model.trim() === opt.model}
                        onclick={() => {
                          agentChosen = true;
                          model = opt.model ?? "";
                          openPopover = null;
                          restoreFocusTo(agentTriggerEl);
                        }}
                      >
                        <span class="min-w-0 flex-1 truncate text-xs font-mono text-textPrimary">{opt.label}</span>
                        {#if model.trim() === opt.model}<Check size={12} class="text-accent shrink-0" aria-hidden="true" />{/if}
                      </button>
                    {/each}
                  </div>

                  <div class="flex items-center gap-1.5">
                    <input
                      class="gp-field font-mono flex-1 min-w-0"
                      data-size="sm"
                      bind:value={model}
                      placeholder="Custom model id…"
                      aria-label="Custom model id"
                      spellcheck="false"
                    />
                    {#if modelOverridden}
                      <button
                        type="button"
                        class="gp-icon-btn shrink-0"
                        data-size="sm"
                        title="Reset to default model"
                        aria-label="Reset to default model"
                        onclick={() => (model = defaultForAgent)}
                      >
                        <RotateCcw size={11} aria-hidden="true" />
                      </button>
                    {/if}
                  </div>
                {/if}

                {#if agent === "claude"}
                  <label class="flex items-center justify-between gap-2 px-1">
                    <span class="gp-label">Reasoning effort</span>
                    <select class="gp-select text-meta min-w-0" data-size="sm" data-testid="mavi-start-effort" bind:value={effort}>
                      <option value="">Default</option>
                      {#each EFFORT_LEVELS as level (level)}
                        <option value={level}>{level}</option>
                      {/each}
                    </select>
                  </label>
                {/if}
              </div>
            </div>
          {/if}
        </div>

        <!-- Target pill -->
        <div class="relative" data-mavi-start-pop={`${uid}-target`}>
          <button
            type="button"
            bind:this={targetTriggerEl}
            class="gp-chip cursor-pointer px-2.5 py-1 text-xs gap-1.5"
            data-tone="neutral"
            aria-expanded={openPopover === "target"}
            aria-haspopup="dialog"
            data-testid="mavi-start-target-pill"
            onclick={() => togglePopover("target")}
          >
            {#if where === "ssh" && agent === "claude"}
              <Server size={12} class="text-textMuted" aria-hidden="true" />
              <span class="text-textPrimary truncate max-w-36">{host.trim() || "SSH host"}</span>
            {:else}
              <Laptop size={12} class="text-textMuted" aria-hidden="true" />
              <span class="text-textPrimary truncate max-w-36">
                {$currentRepoPath ? displayName($currentRepoPath) : "No repository"}
              </span>
              {#if newWorktree && $currentRepoPath}
                <span class="text-accent">· worktree</span>
              {/if}
            {/if}
            <ChevronDown size={11} class="text-textMuted" aria-hidden="true" />
          </button>

          {#if openPopover === "target"}
            <div
              use:portal={"body"}
              use:popover={popoverConfig("target", targetTriggerEl)}
              in:popupEnter
              out:popoverExit
              data-mavi-start-pop={`${uid}-target`}
              class="mavi-start-popover fixed gp-menu w-80"
              style:z-index={LAYERS.MENU}
              role="dialog"
              aria-label="Where the agent runs"
            >
              <div class="p-2.5 flex flex-col gap-2.5">
                <div class="gp-segmented w-full" data-size="sm" role="group" aria-label="Target environment">
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1.5"
                    data-active={where === "local"}
                    aria-pressed={where === "local"}
                    onclick={() => (where = "local")}
                  >
                    <Laptop size={12} aria-hidden="true" />
                    <span>This repository</span>
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1.5"
                    data-active={where === "ssh"}
                    aria-pressed={where === "ssh"}
                    disabled={!supportsSsh}
                    title={agent === "agy"
                      ? "Antigravity sessions run locally in the terminal dock"
                      : supportsSsh
                        ? "Run on an SSH host"
                        : `${agentLabel} threads run only in a local worktree`}
                    onclick={chooseSsh}
                  >
                    <Server size={12} aria-hidden="true" />
                    <span>SSH host</span>
                  </button>
                </div>

                {#if where === "local"}
                  {#if $currentRepoPath}
                    <div class="rounded-lg bg-background/50 px-2.5 py-2 flex flex-col gap-1">
                      <span class="text-xs font-medium text-textPrimary truncate">{displayName($currentRepoPath)}</span>
                      <span class="text-micro text-textMuted font-mono truncate" title={$currentRepoPath}>{$currentRepoPath}</span>
                    </div>
                    <Checkbox
                      label="Run in a new worktree"
                      description={busyHere
                        ? "Another Mavi thread is working in this repository; a thread needs a worktree of its own."
                        : "A sibling worktree on a new mavi/ branch, so this thread's changes stay apart."}
                      checked={newWorktree}
                      onchange={(next) => (newWorktree = next)}
                    />
                  {:else}
                    <p class="text-meta text-textMuted">Open a repository first.</p>
                  {/if}
                {:else}
                  <p class="text-meta text-textMuted">Configure host, directory, and connection check below the composer.</p>
                {/if}
              </div>
            </div>
          {/if}
        </div>

        <!-- Mode pill (Claude Code and Codex threads) -->
        {#if hasModes}
          <MaviModePicker
            {mode}
            place="below"
            requireBypassAck={false}
            remote={where === "ssh"}
            testId="mavi-start-mode-pill"
            onSelect={(next) => {
              openPopover = null;
              if (next !== mode) acknowledged = false;
              mode = next;
            }}
          />
        {/if}
      </div>

      <div class="flex items-center gap-1.5 shrink-0">
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Attach files"
          title={supportsAttachments ? "Attach files (/attach)" : `${agentLabel} threads take text only`}
          disabled={!supportsAttachments}
          onmousedown={(e) => e.preventDefault()}
          onclick={() => void pickFiles()}
        >
          <Paperclip size={12} aria-hidden="true" />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Insert / command"
          title="Commands (/)"
          onmousedown={(e) => e.preventDefault()}
          onclick={() => void insertTrigger("/")}
        >
          <Slash size={12} aria-hidden="true" />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Mention @ file"
          title="Files (@)"
          onmousedown={(e) => e.preventDefault()}
          onclick={() => void insertTrigger("@")}
        >
          <AtSign size={12} aria-hidden="true" />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Pick & agent or model"
          title="Agents & models (&)"
          onmousedown={(e) => e.preventDefault()}
          onclick={() => void insertTrigger("&")}
        >
          <span class="text-xs font-mono leading-none">&amp;</span>
        </button>

        {#if onCancel}
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => void handleCancel()}>
            Cancel
          </button>
        {/if}
        <button type="submit" class="gp-btn" data-variant="primary" data-size="md" disabled={!ready || starting}>
          {#if starting}<LoaderCircle size={12} class="animate-spin" aria-hidden="true" />{/if}
          <span>Start</span>
        </button>
        <span class="gp-keycap">{sendKeyLabel}</span>
      </div>
    </div>
  </div>

  {#if joinedDraft && message.trim()}
    <p class="gp-notice text-meta w-full mx-0" data-tone="info" role="status">
      Added to the draft you hadn't sent. Its text, files and settings are kept.
      {#if seed.dropped > 0}
        {seed.dropped === 1 ? "1 file is" : `${seed.dropped} files are`} left out: a message takes at most {MAX_MAVI_ATTACHMENTS}.
      {/if}
    </p>
  {/if}
  {#if error}
    <p class="gp-notice gp-notice-error text-meta w-full mx-0" role="alert">{error}</p>
  {/if}

  {#if where === "ssh" && agent === "claude"}
    <div class="mavi-ssh w-full flex flex-col gap-2.5 px-1">
      {#if attachments.some((a) => a.kind === "directory")}
        <p class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
          Folders are not copied to the host, so the agent there can't read them. Attach the files it needs instead.
        </p>
      {/if}
      {#if attachments.some((a) => a.kind === "file")}
        <p class="text-meta text-textMuted">
          Attached files are copied to a private temporary directory on the host and removed when the thread ends.
        </p>
      {/if}
      <div class="mavi-ssh-fields grid gap-2.5">
        <label class="grid gap-1 min-w-0">
          <span class="gp-label">Host</span>
          <input
            class="gp-field w-full"
            list="mavi-ssh-hosts"
            bind:value={host}
            placeholder="devbox or me@devbox.lan"
            autocomplete="off"
            spellcheck="false"
          />
          <datalist id="mavi-ssh-hosts">
            {#each hosts as h (h)}<option value={h}></option>{/each}
          </datalist>
        </label>
        <label class="grid gap-1 min-w-0">
          <span class="gp-label">Directory on the host</span>
          <input class="gp-field font-mono w-full" bind:value={dir} placeholder="~/code/app" spellcheck="false" />
        </label>
      </div>
      <div class="flex flex-wrap items-center gap-2.5">
        <button type="button" class="gp-btn" disabled={!host.trim() || probing} onclick={check}>
          {#if probing}<LoaderCircle size={12} class="animate-spin" aria-hidden="true" />{/if} Check connection
        </button>
        {#if probe}
          <span class="text-meta inline-flex items-center gap-1" class:text-ok={probeOk} class:text-danger={!probeOk} role="status">
            {#if probeOk}<CircleCheck size={12} aria-hidden="true" />{:else}<TriangleAlert size={12} aria-hidden="true" />{/if}
            {probe.message}
            <span class="text-textMuted">· {probe.millis} ms</span>
          </span>
        {/if}
      </div>
      <p class="text-micro text-textMuted leading-relaxed">
        Uses your ssh config, keys and known hosts. The agent runs on the host for as long as this connection lasts; if it drops, resume the thread to continue the conversation.
      </p>
    </div>
  {/if}

  {#if agent === "agy"}
    <div class="w-full flex flex-col items-center gap-2">
      {#if agyHasInMemoryImage}
        <p class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
          Clipboard images without a file path can't be sent directly to Antigravity; save the image to a file first.
        </p>
      {/if}
      <p class="text-meta text-textMuted flex items-center gap-1.5">
        <LauncherIcon kind="agy" size={12} />
        <span>Starts an Antigravity session in the terminal dock</span>
      </p>
      {#if agyModelDiffersFromDefault}
        <div class="w-full rounded-xl bg-background/50 px-3 py-2 flex flex-col gap-1.5">
          <Checkbox
            label="Save as Antigravity default before opening"
            description={model.trim()
              ? `Updates Settings → Agents so Antigravity starts with ${model.trim()}.`
              : "Clears Antigravity's saved model override in Settings → Agents."}
            checked={applyAgyModelAsDefault}
            onchange={(next) => (applyAgyModelAsDefault = next)}
          />
          {#if !applyAgyModelAsDefault}
            <p class="gp-notice text-meta mx-0" data-tone="warn" role="status">
              Antigravity reads its model from Settings → Agents ({defaultAgyModel || "Default"}); this choice won't apply unless saved as default.
            </p>
          {/if}
        </div>
      {/if}
    </div>
  {/if}

  {#if agent === "codex" || agent === "acp"}
    <div class="w-full flex flex-col items-center gap-2">
      {#if attachments.length > 0}
        <p class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
          {agentLabel} threads take text only. Remove the attachments to start.
        </p>
      {/if}
      {#if agent === "acp"}
        <p class="text-meta text-textMuted text-center">
          Runs {selectedAcpLauncher ? `${selectedAcpLauncher.label} (${selectedAcpLauncher.binary})` : "a custom launcher"} over ACP in this repository.
          It asks through its own permission requests, Mavi's modes do not apply, and it starts anew when resumed.
        </p>
      {/if}
    </div>
  {/if}

  {#if mode === "bypass" && hasModes}
    <div role="alert" class="gp-notice w-full mx-0" data-tone="danger">
      <Checkbox
        label="I understand the agent will run any command and edit any file without asking."
        checked={acknowledged}
        onchange={(next) => (acknowledged = next)}
      />
    </div>
  {/if}

  {#if terminalAgentsHere > 0 && !newWorktree && (where === "local" || agent === "agy")}
    <div class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
      {terminalAgentsHere === 1 ? "An agent terminal is" : `${terminalAgentsHere} agent terminals are`} running in this checkout.
      Its edits would show in this thread as other changes; a new worktree keeps them apart.
    </div>
  {/if}

  {#if message.length === 0 && !prefill}
    <div class="flex flex-wrap justify-center gap-2" aria-label="Quick-start prompts">
      {#each QUICK_PROMPTS as prompt (prompt)}
        <button
          type="button"
          class="gp-chip cursor-pointer px-3 py-1 text-meta hover:text-textPrimary"
          data-tone="neutral"
          onclick={() => void pickQuickPrompt(prompt)}
        >
          {prompt}
        </button>
      {/each}
    </div>
  {/if}
</form>

<style>
  .mavi-start-shell {
    max-width: var(--mavi-lane-max, 46rem);
  }
  .mavi-hero {
    padding: 14px 16px 12px;
    transition: border-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-hero-drop {
    border-color: rgb(var(--c-accent) / 0.65);
    background: rgb(var(--c-accent) / 0.06);
  }
  .mavi-hero-input {
    display: block;
    width: 100%;
    min-height: 112px;
    resize: none;
    background: transparent;
    border: 0;
    outline: none;
    padding: 2px 2px 8px;
    -webkit-text-fill-color: rgb(var(--c-text));
  }
  .mavi-hero-input::placeholder {
    color: rgb(var(--c-text-faint));
    -webkit-text-fill-color: rgb(var(--c-text-faint));
  }
  .mavi-start-popover {
    max-height: min(72vh, 26rem);
    overflow-y: auto;
  }
  .mavi-ssh {
    container-type: inline-size;
  }
  .mavi-ssh-fields {
    grid-template-columns: minmax(0, 1fr);
  }
  @container (min-width: 420px) {
    .mavi-ssh-fields {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
</style>
