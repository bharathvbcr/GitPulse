<script lang="ts">
  /**
   * Starts a thread from a single elevated composer hero sitting on the calm
   * canvas. Inline triggers (`/`, `@`, `&`) complete commands, repository files,
   * and agents/models directly at the caret, while anchored popovers in the
   * card toolbar hold agent/model, target, and permission mode choices.
   */
  import { onMount, tick, untrack } from "svelte";
  import { get } from "svelte/store";
  import {
    AtSign,
    Check,
    ChevronDown,
    CircleCheck,
    GitBranch,
    Laptop,
    LoaderCircle,
    Paperclip,
    RefreshCw,
    RotateCcw,
    Server,
    Slash,
    TriangleAlert,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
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
  import type { MaviAttachmentDraft } from "../../mavi/types";
  import {
    applyTriggerReplacement,
    buildAgentModelOptions,
    detectTrigger,
    filterAgentModels,
    filterRepoFiles,
    filterSlashCommands,
    type AgentModelOption,
    type SlashCommandItem,
    type TriggerKind,
  } from "../../mavi/composerTriggers";
  import { isTauri } from "../../platform";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { agentDefaults, agentDefaultsStore, saveAgentDefaults } from "../../stores/agentDefaultsStore";
  import { effectiveMode, modelChoiceOf } from "../../terminal/agentDefaults";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { terminalLaunchRequests } from "../../terminal/launchRequests";
  import { listRepoFiles } from "../../files/repoListing";
  import { planWorktree, slugFromMessage } from "../../mavi/worktreeStart";
  import {
    buildAddWorktreeRequest,
    checkoutOccupancy,
    filterSelectableWorktrees,
    isCheckoutOccupiedByMavi,
    resolveMutationTarget,
    runningTerminalAgentsIn,
    type LocalCheckoutMode,
  } from "../../mavi/targetSelection";
  import { reportFailure } from "../../stores/mutationOutcome";
  import { worktreeSetupNotices, type BranchInfo, type WorktreeInfo } from "../../branches/types";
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
    onCancel,
    onOpenCustomize,
    prefill = "",
    preferWorktree = false,
    initialRepoPath,
    initialBaseBranch,
    initialBranchName,
    initialAgent,
    initialModel,
    initialAttachments,
    dropActive = false,
  }: {
    onStarted: (key: string) => void;
    onCancel?: () => void;
    onOpenCustomize?: () => void;
    /** The start of the first message, from a request elsewhere in the app. */
    prefill?: string;
    preferWorktree?: boolean;
    initialRepoPath?: string;
    initialBaseBranch?: string;
    initialBranchName?: string;
    initialAgent?: "claude" | "agy";
    initialModel?: string;
    initialAttachments?: readonly MaviAttachmentDraft[];
    dropActive?: boolean;
  } = $props();

  const uid = $props.id();
  const openTabs = repoStore.openTabs;
  const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
  const composeStamp = Date.now();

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
  function seededModelFor(kind: "claude" | "agy"): string {
    try {
      return modelChoiceOf(agentDefaults().defaults, kind).model ?? "";
    } catch {
      return "";
    }
  }

  let defaultClaudeModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "claude").model ?? "");
  let defaultAgyModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "agy").model ?? "");

  let agentChosen = false;
  let agent = $state<"claude" | "agy">(untrack(() => initialAgent ?? maviPrefs.defaultAgent));
  $effect(() => {
    const pref = maviPrefs.defaultAgent;
    if (!initialAgent && !agentChosen) {
      agent = pref;
      if (pref === "agy" && untrack(() => where) === "ssh") where = "local";
    }
  });

  let where = $state<"local" | "ssh">("local");
  let host = $state("");
  let dir = $state("~/");
  let hosts = $state<string[]>([]);
  let probe = $state<Probe | null>(null);
  let probing = $state(false);
  let mode = $state<MaviModeId>(seededMode());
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
    untrack(() => initialModel ?? seededModelFor(initialAgent ?? maviPrefs.defaultAgent)),
  );
  let applyAgyModelAsDefault = $state(true);
  let message = $state(untrack(() => prefill));
  let attachments = $state<MaviAttachmentDraft[]>(untrack(() => [...(initialAttachments ?? [])]));
  let caret = $state(untrack(() => prefill.length));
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
      onDismiss: (reason) => {
        if (openPopover === kind) openPopover = null;
        if (reason === "escape") restoreFocusTo(anchorEl);
      },
    };
  }

  function togglePopover(kind: Exclude<ToolbarPopover, null>) {
    openPopover = openPopover === kind ? null : kind;
    if (openPopover === "agent") ensureAgentCatalogs();
  }

  // Trigger menu state (`/`, `@`, `&`)
  let triggerSuppressed = $state(false);
  let selectedIndex = $state(0);
  let lastTriggerSignature = "";

  let repoFiles = $state<readonly string[]>([]);
  let repoFilesLoading = $state(false);
  let loadedRepoFor = "";

  // Target repository and checkout state
  let repoChosen = false;
  let selectedRepoPath = $state<string | null>(
    untrack(() => initialRepoPath?.trim() || $currentRepoPath),
  );
  $effect(() => {
    if (!repoChosen && !initialRepoPath) {
      selectedRepoPath = $currentRepoPath;
    }
  });
  let effectiveRepoPath = $derived(selectedRepoPath ?? $currentRepoPath);
  let repoChoices = $derived.by(() => {
    const choices: { path: string; label: string }[] = [];
    for (const tab of $openTabs) {
      choices.push({ path: tab.path, label: tab.label || displayName(tab.path) });
    }
    if (
      effectiveRepoPath &&
      !choices.some((item) => sameRepo(item.path, effectiveRepoPath!, pathOpts))
    ) {
      choices.unshift({ path: effectiveRepoPath, label: displayName(effectiveRepoPath) });
    }
    return choices;
  });

  function ensureRepoFiles() {
    const repo = effectiveRepoPath;
    if (!repo || (loadedRepoFor === repo && repoFiles.length > 0)) return;
    if (repoFilesLoading && loadedRepoFor === repo) return;
    loadedRepoFor = repo;
    repoFilesLoading = true;
    void listRepoFiles(repo)
      .then((list) => {
        if (loadedRepoFor === repo) repoFiles = list;
      })
      .catch(() => {
        if (loadedRepoFor === repo) repoFiles = [];
      })
      .finally(() => {
        if (loadedRepoFor === repo) repoFilesLoading = false;
      });
  }

  $effect(() => {
    const repo = effectiveRepoPath;
    if (loadedRepoFor && repo !== loadedRepoFor) {
      repoFiles = [];
      loadedRepoFor = "";
      repoFilesLoading = false;
    }
  });

  let requestedCatalogs = false;
  function ensureAgentCatalogs() {
    if (requestedCatalogs) return;
    requestedCatalogs = true;
    void loadAgentModels("claude").catch(() => {});
    void loadAgentModels("agy").catch(() => {});
  }

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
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
  let activeCatalogState = $derived(agent === "claude" ? claudeCatalogState : agyCatalogState);
  let activeCatalogLoading = $derived(activeCatalogState?.status === "loading");
  let activeCatalogError = $derived(
    activeCatalogState?.status === "failed" ? activeCatalogState.message : null,
  );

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
    if (!activeTrigger) return;
    if (activeTrigger.kind === "@") ensureRepoFiles();
    else if (activeTrigger.kind === "&") ensureAgentCatalogs();
  });

  let slashCommands = $derived(
    activeTrigger?.kind === "/" ? filterSlashCommands(activeTrigger.query, { inThread: false, working: false }) : [],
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

  let pickerModelsForActiveAgent = $derived(
    allAgentModels.filter((opt) => opt.agent === agent && !opt.isAgentDefault),
  );

  let liveAgents = $derived(runningAgents($terminalSessions));

  /** A live thread already works in this repository: the host allows one per worktree. */
  let busyHere = $derived(
    isCheckoutOccupiedByMavi(effectiveRepoPath, maviStore.records, (r) => maviStore.summaryOf(r), pathOpts),
  );
  /** Agent terminals already working in this checkout (their edits are not this thread's). */
  let terminalAgentsHere = $derived(runningTerminalAgentsIn(effectiveRepoPath, liveAgents, pathOpts));

  let checkoutMode = $state<LocalCheckoutMode>(
    untrack(() =>
      preferWorktree || Boolean(initialBranchName?.trim()) || Boolean(initialBaseBranch?.trim())
        ? "new"
        : "current",
    ),
  );
  let selectedWorktreePath = $state<string | null>(null);
  let baseBranch = $state(untrack(() => initialBaseBranch?.trim() ?? ""));
  let branchEdited = $state(untrack(() => Boolean(initialBranchName?.trim())));
  let customBranch = $state(untrack(() => initialBranchName?.trim() ?? ""));

  let seededPlan = $derived(
    effectiveRepoPath
      ? planWorktree(
          effectiveRepoPath,
          slugFromMessage(message || fallbackTitleForAttachments(attachments), composeStamp),
        )
      : null,
  );
  $effect(() => {
    if (!branchEdited) {
      customBranch = seededPlan?.branch ?? "";
    }
  });

  // Lazy-loaded worktrees (depth: "listing") and branches for the target repository
  let worktrees = $state<WorktreeInfo[]>([]);
  let worktreesLoading = $state(false);
  let worktreesError = $state<string | null>(null);
  let worktreesLoadedFor = $state<string | null>(null);
  let worktreesTicket = 0;

  let branches = $state<BranchInfo[]>([]);
  let branchesLoading = $state(false);
  let branchesError = $state<string | null>(null);
  let branchesLoadedFor = $state<string | null>(null);
  let branchesTicket = 0;

  async function ensureWorktrees(repo: string, force = false) {
    if (!force && worktreesLoadedFor === repo) return;
    const ticket = ++worktreesTicket;
    worktreesLoading = true;
    worktreesError = null;
    try {
      const list = await invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath: repo, depth: "listing" });
      if (ticket !== worktreesTicket) return;
      worktrees = list;
      worktreesLoadedFor = repo;
    } catch (e) {
      if (ticket !== worktreesTicket) return;
      worktrees = [];
      worktreesError = e instanceof Error ? e.message : String(e);
    } finally {
      if (ticket === worktreesTicket) worktreesLoading = false;
    }
  }

  async function ensureBranches(repo: string, force = false) {
    if (!force && branchesLoadedFor === repo) return;
    const ticket = ++branchesTicket;
    branchesLoading = true;
    branchesError = null;
    try {
      const list = await invoke<BranchInfo[]>("cmd_list_branches", { repoPath: repo });
      if (ticket !== branchesTicket) return;
      branches = list;
      branchesLoadedFor = repo;
    } catch (e) {
      if (ticket !== branchesTicket) return;
      branches = [];
      branchesError = e instanceof Error ? e.message : String(e);
    } finally {
      if (ticket === branchesTicket) branchesLoading = false;
    }
  }

  $effect(() => {
    if (openPopover !== "target" || where !== "local" || !effectiveRepoPath) return;
    const repo = effectiveRepoPath;
    if (checkoutMode === "existing") {
      untrack(() => void ensureWorktrees(repo));
    } else if (checkoutMode === "new") {
      untrack(() => void ensureBranches(repo));
    }
  });

  function selectTargetRepo(nextPath: string) {
    repoChosen = true;
    if (effectiveRepoPath && sameRepo(nextPath, effectiveRepoPath, pathOpts)) return;
    selectedRepoPath = nextPath;
    selectedWorktreePath = null;
    baseBranch = "";
    worktreesTicket += 1;
    worktrees = [];
    worktreesError = null;
    worktreesLoadedFor = null;
    worktreesLoading = false;
    branchesTicket += 1;
    branches = [];
    branchesError = null;
    branchesLoadedFor = null;
    branchesLoading = false;
    repoFiles = [];
    loadedRepoFor = "";
    repoFilesLoading = false;
    if (activeTrigger?.kind === "@") ensureRepoFiles();
  }

  let selectableWorktrees = $derived(filterSelectableWorktrees(worktrees, effectiveRepoPath, pathOpts));
  function worktreeStatus(path: string) {
    return checkoutOccupancy(path, maviStore.records, (r) => maviStore.summaryOf(r), liveAgents, pathOpts);
  }
  let selectedWorktreeInfo = $derived(
    selectedWorktreePath
      ? selectableWorktrees.find((wt) => sameRepo(wt.path, selectedWorktreePath!, pathOpts)) ?? null
      : null,
  );
  let localBranches = $derived(branches.filter((b) => !b.is_remote));
  let remoteBranches = $derived(branches.filter((b) => b.is_remote));
  let hasInitialBaseInList = $derived(
    !baseBranch || branches.some((b) => b.name === baseBranch),
  );

  $effect(() => {
    if (busyHere && checkoutMode === "current") {
      checkoutMode = "new";
    }
  });
  $effect(() => {
    if (
      checkoutMode === "existing" &&
      selectedWorktreePath &&
      worktreeStatus(selectedWorktreePath).occupied
    ) {
      selectedWorktreePath = null;
    }
  });

  let activeCheckoutPath = $derived(
    checkoutMode === "existing" ? selectedWorktreePath : effectiveRepoPath,
  );
  let localReady = $derived(
    checkoutMode === "existing"
      ? Boolean(selectedWorktreePath && !worktreeStatus(selectedWorktreePath).occupied)
      : checkoutMode === "current"
        ? Boolean(effectiveRepoPath && !busyHere)
        : Boolean(effectiveRepoPath),
  );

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
    if (message) fit();
    if (typeof document !== "undefined" && !document.querySelector("[data-dialog-scrim]")) {
      promptEl?.focus();
    }
  });

  let defaultForAgent = $derived(agent === "claude" ? defaultClaudeModel : defaultAgyModel);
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
        ? localReady
        : (mode !== "bypass" || acknowledged) &&
          (where === "local" ? localReady : host.trim().length > 0 && dir.trim().length > 0 && probeOk)),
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
      void pickFiles();
      return;
    }
    if (cmd.id === "worktree") {
      await applyReplacement("");
      if (busyHere) {
        checkoutMode = "new";
        toastStore.info("Another Mavi thread is working in this repository, so a new worktree is required.");
      } else {
        checkoutMode = checkoutMode === "new" ? "current" : "new";
      }
      return;
    }
    if (cmd.kind === "prompt") {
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

  function switchAgent(nextAgent: "claude" | "agy") {
    if (agent === nextAgent) return;
    agentChosen = true;
    agent = nextAgent;
    model = nextAgent === "claude" ? defaultClaudeModel : defaultAgyModel;
    if (nextAgent === "agy") {
      where = "local";
      acknowledged = false;
    }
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
        inspected.map((info) => attachmentDraftFromInfo(info, activeCheckoutPath ?? effectiveRepoPath)),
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
        const picked = await maviClient.pickFiles(activeCheckoutPath ?? effectiveRepoPath);
        if (picked.length === 0) return;
        mergeIncomingAttachments(
          picked.map((info) => attachmentDraftFromInfo(info, activeCheckoutPath ?? effectiveRepoPath)),
        );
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

  async function resolveLocalCheckout(): Promise<string | null> {
    const baseRepo = effectiveRepoPath;
    if (!baseRepo) return null;
    if (checkoutMode === "new") {
      return await createWorktree(baseRepo);
    }
    if (checkoutMode === "existing") {
      if (!selectedWorktreePath || worktreeStatus(selectedWorktreePath).occupied) {
        error = "Select an idle worktree before starting.";
        return null;
      }
      return selectedWorktreePath;
    }
    if (busyHere) {
      error = "Another Mavi thread is already working in this checkout.";
      return null;
    }
    return baseRepo;
  }

  async function start() {
    if (!ready || starting) return;
    starting = true;
    error = null;
    try {
      const finalMessage = message.trim();
      if (agent === "agy") {
        const repoPath = await resolveLocalCheckout();
        if (!repoPath) return;
        if (agyModelDiffersFromDefault && applyAgyModelAsDefault) {
          await persistAgyModelDefault(model);
        }
        if (checkoutMode === "new") {
          await repoStore.trustRepo(repoPath);
          await repoStore.openRepo(repoPath, { activate: true });
        }
        const launchPrompt = formatAttachmentsForPlainPrompt(finalMessage, attachments, repoPath);
        const opened = terminalLaunchRequests.request(repoPath, "agy", launchPrompt);
        repoStore.setTerminalOpen(true);
        await opened;
        message = "";
        attachments = [];
        caret = 0;
        onCancel?.();
        return;
      }

      let repoPath: string | null = null;
      if (where === "local") {
        repoPath = await resolveLocalCheckout();
        if (!repoPath) return;
      }
      const key = await maviStore.create({
        target:
          where === "local"
            ? { kind: "local", repoPath: repoPath! }
            : { kind: "ssh", host: host.trim(), dir: dir.trim() },
        mode,
        acknowledged: mode === "bypass" ? acknowledged : false,
        model: model.trim() || undefined,
        firstMessage: finalMessage,
        attachments: attachments.length > 0 ? [...attachments] : undefined,
      });
      onStarted(key);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      starting = false;
    }
  }

  /** Creates the sibling worktree; its path, or null after saying why not. */
  async function createWorktree(repo: string): Promise<string | null> {
    const plan = planWorktree(
      repo,
      slugFromMessage(message || fallbackTitleForAttachments(attachments), composeStamp),
      customBranch.trim() || undefined,
    );
    if (!plan) {
      error = "Couldn't work out where to put a sibling worktree for this repository.";
      return null;
    }
    let target = resolveMutationTarget(repo, $openTabs, repoStore.captureTarget(), pathOpts);
    if (!target) {
      await repoStore.openRepo(repo, { activate: false });
      target = resolveMutationTarget(repo, get(repoStore.openTabs), repoStore.captureTarget(), pathOpts);
    }
    const outcome = await repoStore.addWorktree(
      buildAddWorktreeRequest(plan, baseBranch),
      target ?? undefined,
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

    // keyCode 229 is the Enter that confirms an IME composition in WebKit.
    if (event.isComposing || event.keyCode === 229) return;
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
      placement="below"
      commands={slashCommands}
      files={matchedFiles}
      filesLoading={repoFilesLoading}
      agentModels={matchedAgentModels}
      {modelsLoading}
      selectedIndex={activeMenuIndex}
      onSelectCommand={(cmd) => void selectCommand(cmd)}
      onSelectFile={(path) => void selectFile(path)}
      onSelectAgentModel={(opt) => void selectAgentModel(opt)}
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
        <MaviAttachmentBar {attachments} root={activeCheckoutPath ?? effectiveRepoPath} onRemove={removeAttachment} />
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
            <LauncherIcon kind={agent} size={13} />
            <span class="font-medium text-textPrimary">{agent === "agy" ? "Antigravity" : "Claude Code"}</span>
            <span class="text-textMuted font-mono truncate">{model.trim() || "Default"}</span>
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
                    data-active={agent === "agy"}
                    aria-pressed={agent === "agy"}
                    onclick={() => switchAgent("agy")}
                  >
                    <LauncherIcon kind="agy" size={12} />
                    <span>Antigravity</span>
                  </button>
                </div>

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
                    onclick={() => void loadAgentModels(agent, true)}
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
                    <p class="px-2.5 py-1.5 text-micro text-warn leading-snug">{activeCatalogError}</p>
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
                {effectiveRepoPath ? displayName(effectiveRepoPath) : "No repository"}
              </span>
              {#if checkoutMode === "new" && effectiveRepoPath}
                <span class="text-accent truncate max-w-28" title={customBranch.trim() || "New worktree"}>
                  · {customBranch.trim() || "new worktree"}
                </span>
              {:else if checkoutMode === "existing" && effectiveRepoPath}
                <span class="text-accent truncate max-w-28">
                  · {selectedWorktreeInfo?.branch || selectedWorktreeInfo?.name || "pick worktree"}
                </span>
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
              class="mavi-start-popover fixed gp-menu w-96"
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
                    <span>Local</span>
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1.5"
                    data-active={where === "ssh"}
                    aria-pressed={where === "ssh"}
                    disabled={agent === "agy"}
                    title={agent === "agy" ? "Antigravity sessions run locally in the terminal dock" : "Run on an SSH host"}
                    onclick={chooseSsh}
                  >
                    <Server size={12} aria-hidden="true" />
                    <span>SSH host</span>
                  </button>
                </div>

                {#if where === "local"}
                  {#if repoChoices.length > 0 && effectiveRepoPath}
                    <label class="grid gap-1 min-w-0">
                      <span class="gp-label">Repository</span>
                      <select
                        class="gp-select w-full text-xs"
                        aria-label="Target repository"
                        data-testid="mavi-target-repo-select"
                        value={effectiveRepoPath}
                        onchange={(e) => selectTargetRepo((e.currentTarget as HTMLSelectElement).value)}
                      >
                        {#each repoChoices as choice (choice.path)}
                          <option value={choice.path}>{choice.label}</option>
                        {/each}
                      </select>
                      <span class="text-micro text-textMuted font-mono truncate" title={effectiveRepoPath}>
                        {effectiveRepoPath}
                      </span>
                    </label>

                    <div class="grid gap-1.5">
                      <span class="gp-label">Checkout</span>
                      <div
                        class="gp-segmented w-full"
                        data-size="sm"
                        role="group"
                        aria-label="Local checkout mode"
                        data-testid="mavi-target-checkout-mode"
                      >
                        <button
                          type="button"
                          class="gp-seg-btn flex-1"
                          data-active={checkoutMode === "current"}
                          aria-pressed={checkoutMode === "current"}
                          disabled={busyHere}
                          title={busyHere ? "Occupied by another live Mavi thread" : "Run directly in this checkout"}
                          data-testid="mavi-checkout-mode-current"
                          onclick={() => (checkoutMode = "current")}
                        >
                          Current checkout
                        </button>
                        <button
                          type="button"
                          class="gp-seg-btn flex-1"
                          data-active={checkoutMode === "existing"}
                          aria-pressed={checkoutMode === "existing"}
                          data-testid="mavi-checkout-mode-existing"
                          onclick={() => (checkoutMode = "existing")}
                        >
                          Existing worktree
                        </button>
                        <button
                          type="button"
                          class="gp-seg-btn flex-1"
                          data-active={checkoutMode === "new"}
                          aria-pressed={checkoutMode === "new"}
                          data-testid="mavi-checkout-mode-new"
                          onclick={() => (checkoutMode = "new")}
                        >
                          New worktree
                        </button>
                      </div>
                    </div>

                    {#if checkoutMode === "current"}
                      <p class="text-micro text-textMuted leading-snug">
                        Runs directly in <span class="font-mono text-textPrimary">{displayName(effectiveRepoPath)}</span>.
                      </p>
                    {:else if checkoutMode === "existing"}
                      <div class="flex flex-col gap-1.5" data-testid="mavi-existing-worktrees">
                        <div class="flex items-center justify-between gap-2">
                          <span class="gp-label">Linked worktrees</span>
                          <button
                            type="button"
                            class="gp-btn"
                            data-variant="ghost"
                            data-size="sm"
                            disabled={worktreesLoading}
                            onclick={() => effectiveRepoPath && void ensureWorktrees(effectiveRepoPath, true)}
                          >
                            <RefreshCw size={11} class={worktreesLoading ? "animate-spin" : ""} aria-hidden="true" />
                            <span>Refresh</span>
                          </button>
                        </div>
                        {#if worktreesLoading && selectableWorktrees.length === 0}
                          <div class="flex items-center gap-1.5 px-2 py-1.5 text-micro text-textMuted">
                            <LoaderCircle size={11} class="animate-spin shrink-0" aria-hidden="true" />
                            <span>Loading worktrees…</span>
                          </div>
                        {:else if worktreesError}
                          <p class="px-2 py-1 text-micro text-warn leading-snug">{worktreesError}</p>
                        {:else if selectableWorktrees.length === 0}
                          <p class="px-2 py-1 text-micro text-textMuted leading-snug">
                            No other linked worktrees found for this repository.
                          </p>
                        {:else}
                          <div class="flex flex-col gap-0.5 max-h-40 overflow-y-auto">
                            {#each selectableWorktrees as wt (wt.path)}
                              {@const status = worktreeStatus(wt.path)}
                              {@const isSelected = Boolean(selectedWorktreePath && sameRepo(selectedWorktreePath, wt.path, pathOpts))}
                              <button
                                type="button"
                                class="gp-menu-item justify-between gap-2 text-left"
                                class:bg-surfaceHover={isSelected}
                                disabled={status.occupied}
                                data-testid="mavi-worktree-option"
                                data-busy={status.occupied ? "true" : "false"}
                                title={status.maviBusy
                                  ? "Occupied by a live Mavi thread"
                                  : status.terminalAgents > 0
                                    ? "Occupied by a running terminal agent"
                                    : wt.path}
                                onclick={() => {
                                  selectedWorktreePath = wt.path;
                                  openPopover = null;
                                }}
                              >
                                <span class="min-w-0 flex-1 flex flex-col">
                                  <span class="text-xs font-mono text-textPrimary truncate flex items-center gap-1">
                                    <GitBranch size={11} class="text-textMuted shrink-0" aria-hidden="true" />
                                    <span class="truncate">{wt.branch || wt.name}</span>
                                  </span>
                                  <span class="text-micro font-mono text-textMuted truncate">{wt.path}</span>
                                </span>
                                {#if status.occupied}
                                  <span class="gp-chip shrink-0" data-tone="warn">
                                    {status.maviBusy ? "Busy · Mavi" : "Busy · Agent"}
                                  </span>
                                {:else if isSelected}
                                  <Check size={12} class="text-accent shrink-0" aria-hidden="true" />
                                {/if}
                              </button>
                            {/each}
                          </div>
                        {/if}
                      </div>
                    {:else}
                      <div class="flex flex-col gap-2" data-testid="mavi-new-worktree-controls">
                        {#if busyHere}
                          <p class="text-micro text-warn leading-snug">
                            Current checkout is busy with another live Mavi thread; starting in a new worktree keeps them apart.
                          </p>
                        {/if}
                        <label class="grid gap-1 min-w-0">
                          <span class="flex items-center justify-between gap-2">
                            <span class="gp-label">Base branch</span>
                            {#if branchesLoading}
                              <LoaderCircle size={11} class="animate-spin text-textMuted" aria-hidden="true" />
                            {/if}
                          </span>
                          <select
                            class="gp-select w-full text-xs font-mono"
                            aria-label="Base branch"
                            data-testid="mavi-target-base-branch"
                            bind:value={baseBranch}
                          >
                            <option value="">Current HEAD</option>
                            {#if !hasInitialBaseInList && baseBranch}
                              <option value={baseBranch}>{baseBranch}</option>
                            {/if}
                            {#if localBranches.length > 0}
                              <optgroup label="Local branches">
                                {#each localBranches as branch (branch.name)}
                                  <option value={branch.name}>
                                    {branch.name}{branch.is_current ? " (current)" : ""}
                                  </option>
                                {/each}
                              </optgroup>
                            {/if}
                            {#if remoteBranches.length > 0}
                              <optgroup label="Remote branches">
                                {#each remoteBranches as branch (branch.name)}
                                  <option value={branch.name}>{branch.name}</option>
                                {/each}
                              </optgroup>
                            {/if}
                          </select>
                          {#if branchesError}
                            <span class="text-micro text-warn leading-snug">{branchesError}</span>
                          {/if}
                        </label>

                        <label class="grid gap-1 min-w-0">
                          <span class="gp-label">New branch name</span>
                          <div class="flex items-center gap-1.5">
                            <input
                              class="gp-field font-mono flex-1 min-w-0"
                              data-size="sm"
                              aria-label="New branch name"
                              data-testid="mavi-target-branch-name"
                              value={customBranch}
                              placeholder={seededPlan?.branch ?? "mavi/thread"}
                              spellcheck="false"
                              oninput={(e) => {
                                branchEdited = true;
                                customBranch = (e.currentTarget as HTMLInputElement).value;
                              }}
                            />
                            {#if branchEdited}
                              <button
                                type="button"
                                class="gp-icon-btn shrink-0"
                                data-size="sm"
                                title="Reset to suggested branch name"
                                aria-label="Reset to suggested branch name"
                                onclick={() => {
                                  branchEdited = false;
                                  customBranch = seededPlan?.branch ?? "";
                                }}
                              >
                                <RotateCcw size={11} aria-hidden="true" />
                              </button>
                            {/if}
                          </div>
                        </label>
                      </div>
                    {/if}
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

        <!-- Mode pill (Claude Code native threads) -->
        {#if agent === "claude"}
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
          title="Attach files (/attach)"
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
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={onCancel}>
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

  {#if error}
    <p class="gp-notice gp-notice-error text-meta w-full mx-0" role="alert">{error}</p>
  {/if}

  {#if where === "ssh" && agent === "claude"}
    <div class="mavi-ssh w-full flex flex-col gap-2.5 px-1">
      {#if attachments.some((a) => a.kind !== "image")}
        <p class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
          Local file paths cannot be read directly on the remote SSH host; inline images still work.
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

  {#if mode === "bypass" && agent === "claude"}
    <div class="gp-notice w-full mx-0" data-tone="danger">
      <Checkbox
        label="I understand the agent will run any command and edit any file without asking."
        checked={acknowledged}
        onchange={(next) => (acknowledged = next)}
      />
    </div>
  {/if}

  {#if terminalAgentsHere > 0 && checkoutMode === "current" && (where === "local" || agent === "agy")}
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
