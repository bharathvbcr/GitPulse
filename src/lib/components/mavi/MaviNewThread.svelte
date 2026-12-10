<script lang="ts">
  /**
   * Starts a thread from a single elevated composer hero sitting on the calm
   * canvas. Inline triggers (`/`, `@`, `&`) complete commands, repository files,
   * and agents/models directly at the caret, while anchored popovers in the
   * card toolbar hold agent/model, target, and permission mode choices.
   */
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import {
    AtSign,
    Check,
    ChevronDown,
    CircleCheck,
    Laptop,
    LoaderCircle,
    Paperclip,
    Puzzle,
    RefreshCw,
    RotateCcw,
    Server,
    Slash,
    TriangleAlert,
  } from "@lucide/svelte";
  import { MAVI_SSH_MODES, maviClient, type MaviModeId, type Probe } from "../../mavi/client";
  import {
    findHarness,
    harnessCapabilitySummary,
    harnessCapabilityTags,
    harnessIconKind,
    modelCatalogLauncherFor,
  } from "../../mavi/harnesses";
  import { maviStore } from "../../mavi/store.svelte";
  import { maviPrefs, type MaviDefaultAgent } from "../../mavi/prefs.svelte";
  import { describeError } from "../../ui/copy/describeFailure";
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
  import type { MaviAttachmentDraft, MaviBackend } from "../../mavi/types";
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
  import { invoke } from "../../ipc/invoke";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { agentDefaults, agentDefaultsStore, saveAgentDefaults } from "../../stores/agentDefaultsStore";
  import { EFFORT_LEVELS, effectiveMode, modelChoiceOf, type EffortLevel } from "../../terminal/agentDefaults";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { terminalLaunchRequests } from "../../terminal/launchRequests";
  import { queryWorkspaceFiles } from "../../files/workspaceTreeClient";
  import { createDispatchController, type DispatchMode } from "../../mavi/dispatchController.svelte";
  import type { WorktreeHooksPreview } from "../../branches/types";
  import { toastStore } from "../../stores/toastStore";
  import { displayName } from "../../repos/paths";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { hostPlatform } from "../../stores/platformStore";
  import { createTriggerComboboxIds, triggerComboboxAttrs } from "../../mavi/triggerCombobox";
  import { isolationStore, loadIsolationState } from "../../stores/isolationStore";
  import { isBypassProhibitedByPosture, isSshBlockedByFloor } from "../../isolation/coverage";
  import Checkbox from "../Checkbox.svelte";
  import LauncherIcon from "../LauncherIcon.svelte";
  import MaviAttachmentBar from "./MaviAttachmentBar.svelte";
  import MaviModePicker from "./MaviModePicker.svelte";
  import MaviPopoverDialog from "./MaviPopoverDialog.svelte";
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
    /** Dispatch hints from a compose request (e.g. a task handoff): target repo, base branch and new branch name. */
    initialRepoPath?: string;
    initialBaseBranch?: string;
    initialBranchName?: string;
    initialAgent?: MaviDefaultAgent;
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

  const EFFORT_LABELS: Record<EffortLevel, string> = {
    low: "Low",
    medium: "Med",
    high: "High",
    xhigh: "XHigh",
    max: "Max",
  };

  function seededMode(): MaviModeId {
    try {
      return (effectiveMode(agentDefaults().defaults, "claude") ?? "ask") as MaviModeId;
    } catch {
      return "ask";
    }
  }
  function seededModelFor(id: string): string {
    const launcher = modelCatalogLauncherFor(findHarness(id, maviStore.harnesses));
    if (!launcher) return "";
    try {
      return modelChoiceOf(agentDefaults().defaults, launcher).model ?? "";
    } catch {
      return "";
    }
  }
  function seededEffortFor(id: string): EffortLevel | "" {
    const launcher = modelCatalogLauncherFor(findHarness(id, maviStore.harnesses));
    if (!launcher) return "";
    try {
      return modelChoiceOf(agentDefaults().defaults, launcher).effort ?? "";
    } catch {
      return "";
    }
  }

  let defaultClaudeModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "claude").model ?? "");
  let defaultCodexModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "codex").model ?? "");
  let defaultAgyModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "agy").model ?? "");

  let agentChosen = false;
  let harnessId = $state<MaviDefaultAgent>(untrack(() => initialAgent ?? maviPrefs.defaultAgent));
  let activeHarness = $derived(findHarness(harnessId, maviStore.harnesses));
  let isTerminalFallback = $derived(activeHarness.terminalFallback);
  /** The chosen agent id; the registry descriptor may still be loading for a custom ACP profile. */
  let agent = $derived<MaviDefaultAgent>(harnessId);
  let harnessKnown = $derived(activeHarness.id === harnessId);

  $effect(() => {
    const pref = maviPrefs.defaultAgent;
    if (!initialAgent && !agentChosen) {
      harnessId = pref;
      const next = findHarness(pref, maviStore.harnesses);
      if (!next.capabilities.supportsSsh && untrack(() => where) === "ssh") where = "local";
    }
  });

  $effect(() => {
    if (!supportsSsh && untrack(() => where) === "ssh") {
      where = "local";
    }
  });

  let isStructuredAgent = $derived(!isTerminalFallback);
  let selectedBackend = $derived<MaviBackend>(
    harnessKnown
      ? activeHarness.backend
      : agent === "codex"
        ? "codex"
        : agent === "agy" || agent.startsWith("acp:")
          ? "acp"
          : "claude",
  );
  let selectedLauncherId = $derived<string | null>(
    harnessKnown ? activeHarness.launcherId : agent.startsWith("acp:") ? agent.slice(4) : null,
  );
  let selectedCapabilities = $derived(
    isStructuredAgent && !(selectedBackend === "acp" && !selectedLauncherId)
      ? (maviStore.capabilitiesFor(selectedBackend, selectedLauncherId) ?? null)
      : null,
  );
  let selectedAgentLabel = $derived(
    harnessKnown
      ? activeHarness.label
      : (selectedCapabilities?.label ??
          (agent === "codex" ? "Codex" : agent.startsWith("acp:") ? agent.slice(4) : "Claude Code")),
  );
  let supportsSsh = $derived(
    isStructuredAgent &&
      (harnessKnown ? activeHarness.capabilities.supportsSsh : true) &&
      (selectedCapabilities?.supports_ssh ?? true),
  );
  let supportsAttachments = $derived(
    isTerminalFallback ? true : (selectedCapabilities?.supports_attachments ?? true),
  );
  /**
   * A harness not installed on this computer can still run over SSH when it
   * supports SSH (the remote host may have it), so it stays selectable.
   */
  function harnessSelectable(item: { available: boolean; capabilities: { supportsSsh: boolean } }): boolean {
    return item.available || item.capabilities.supportsSsh;
  }

  let where = $state<"local" | "ssh">("local");
  let host = $state("");
  let dir = $state("~/");
  let hosts = $state<string[]>([]);
  let probe = $state<Probe | null>(null);
  let probing = $state(false);
  let mode = $state<MaviModeId>(seededMode());
  let acknowledged = $state(false);
  let isolationPosture = $derived($isolationStore.policy.posture);
  let bypassDisabled = $derived(isBypassProhibitedByPosture(isolationPosture));
  let localContainerBlocked = $derived(
    isStructuredAgent && where === "local" && isolationPosture === "container",
  );
  // A verified non-Native enterprise floor refuses remote SSH threads
  // fail-closed on the host (start, mode switch and reconnect); mirror it here.
  let activeFloorPosture = $derived($isolationStore.floor?.min_posture ?? null);
  let sshBlockedByFloor = $derived(isSshBlockedByFloor($isolationStore.floor));
  $effect(() => {
    if (sshBlockedByFloor && where === "ssh") {
      where = "local";
    }
  });
  $effect(() => {
    if (bypassDisabled && mode === "bypass") {
      mode = "ask";
      acknowledged = false;
    }
  });
  // A remote thread offers only the remote modes (spec 004 T-06): moving to
  // ssh with an unattended mode chosen falls back to Ask first, and drops a
  // bypass acknowledgement given for this Mac.
  // The mode picker offers only the remote modes while `where` is ssh, so the
  // one way to hold a refused mode over ssh is this move.
  const SSH_DIR_REJECT_MSG =
    "Directory attachments are not supported on remote SSH threads; attach individual files instead.";

  function chooseSsh() {
    if (sshBlockedByFloor) return;
    where = "ssh";
    if (!MAVI_SSH_MODES.includes(mode)) {
      mode = "ask";
      acknowledged = false;
    }
    const filtered = attachments.filter((a) => a.kind !== "directory");
    if (filtered.length < attachments.length) {
      attachments = filtered;
      toastStore.warning(SSH_DIR_REJECT_MSG);
    }
  }
  let model = $state(
    untrack(() => initialModel ?? seededModelFor(initialAgent ?? maviPrefs.defaultAgent)),
  );
  let effort = $state<EffortLevel | "">(
    untrack(() => seededEffortFor(initialAgent ?? maviPrefs.defaultAgent)),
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

  function togglePopover(kind: Exclude<ToolbarPopover, null>) {
    openPopover = openPopover === kind ? null : kind;
    if (openPopover === "agent") {
      void maviStore.refreshHarnesses();
      ensureAgentCatalogs();
    }
  }

  // Trigger menu state (`/`, `@`, `&`)
  let triggerSuppressed = $state(false);
  let selectedIndex = $state(0);
  let lastTriggerSignature = "";

  let repoFiles = $state<readonly string[]>([]);
  let repoFilesLoading = $state(false);
  let loadedRepoKey = "";
  let repoFileQuerySeq = 0;

  /** The repository the @-file suggestions come from: the dispatch target, else the active tab. */
  function fileSuggestionRepo(): string {
    return dispatch.selectedRepoPath || $currentRepoPath;
  }

  function ensureRepoFiles(query = "") {
    const repo = fileSuggestionRepo();
    if (!repo) return;
    const key = `${repo}\0${query}`;
    if (loadedRepoKey === key && (repoFiles.length > 0 || repoFilesLoading)) return;
    loadedRepoKey = key;
    const seq = ++repoFileQuerySeq;
    repoFilesLoading = true;
    void queryWorkspaceFiles(repo, query, 80)
      .then((res) => {
        if (seq === repoFileQuerySeq && fileSuggestionRepo() === repo) repoFiles = res.files;
      })
      .catch(() => {
        if (seq === repoFileQuerySeq && fileSuggestionRepo() === repo) repoFiles = [];
      })
      .finally(() => {
        if (seq === repoFileQuerySeq && fileSuggestionRepo() === repo) repoFilesLoading = false;
      });
  }

  let requestedCatalogs = false;
  function ensureAgentCatalogs() {
    if (requestedCatalogs) return;
    requestedCatalogs = true;
    void loadAgentModels("claude").catch(() => {});
    void loadAgentModels("codex").catch(() => {});
    void loadAgentModels("agy").catch(() => {});
  }

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
  let codexCatalogState = $derived($agentModelCatalogs.codex);
  let agyCatalogState = $derived($agentModelCatalogs.agy);
  let claudeCatalogModels = $derived(
    claudeCatalogState?.status === "ready"
      ? claudeCatalogState.catalog.models
      : claudeCatalogState?.previous?.models ?? [],
  );
  let codexCatalogModels = $derived(
    codexCatalogState?.status === "ready"
      ? codexCatalogState.catalog.models
      : codexCatalogState?.previous?.models ?? [],
  );
  let agyCatalogModels = $derived(
    agyCatalogState?.status === "ready"
      ? agyCatalogState.catalog.models
      : agyCatalogState?.previous?.models ?? [],
  );
  let modelsLoading = $derived(
    claudeCatalogState?.status === "loading" ||
      codexCatalogState?.status === "loading" ||
      agyCatalogState?.status === "loading",
  );
  let activeCatalogLauncher = $derived(modelCatalogLauncherFor(activeHarness));
  let activeCatalogState = $derived(
    activeCatalogLauncher === "claude"
      ? claudeCatalogState
      : activeCatalogLauncher === "codex"
        ? codexCatalogState
        : activeCatalogLauncher === "agy"
          ? agyCatalogState
          : undefined,
  );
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
    if (activeTrigger.kind === "@") ensureRepoFiles(activeTrigger.query);
    else if (activeTrigger.kind === "&") ensureAgentCatalogs();
  });

  let slashCommands = $derived(
    activeTrigger?.kind === "/" ? filterSlashCommands(activeTrigger.query, { inThread: false, working: false }) : [],
  );
  let matchedFiles = $derived(
    activeTrigger?.kind === "@" ? filterRepoFiles(repoFiles, activeTrigger.query) : [],
  );
  let allAgentModels = $derived(
    buildAgentModelOptions({
      claude: claudeCatalogModels,
      codex: codexCatalogModels,
      agy: agyCatalogModels,
      backends: maviStore.backends,
      harnesses: maviStore.harnesses,
    }),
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
  const comboboxIds = createTriggerComboboxIds(uid);
  let comboboxAttrs = $derived(
    triggerComboboxAttrs({
      uid,
      open: activeTrigger !== null,
      itemCount: menuCount,
      activeIndex: activeMenuIndex,
    }),
  );

  let pickerModelsForActiveAgent = $derived(
    allAgentModels.filter((opt) => opt.agent === activeHarness.id && !opt.isAgentDefault),
  );

  const dispatch = createDispatchController({
    initialRepoPath: untrack(() => initialRepoPath?.trim() || null),
    preferWorktree: untrack(
      () => preferWorktree || Boolean(initialBranchName?.trim()) || Boolean(initialBaseBranch?.trim()),
    ),
    slugSource: () => message || fallbackTitleForAttachments(attachments),
  });
  untrack(() => {
    if (initialBaseBranch?.trim()) dispatch.setStartPoint(initialBaseBranch);
    if (initialBranchName?.trim()) dispatch.setCustomBranch(initialBranchName.trim());
  });

  /** Unified occupancy check on the active checkout (Mavi threads, terminal agents, persisted workbench runs). */
  let busyHere = $derived(dispatch.currentOccupancy.busy);
  let newWorktree = $derived(dispatch.mode === "new");

  $effect(() => {
    if (!dispatch.selectedRepoPath && $currentRepoPath) {
      dispatch.selectRepo($currentRepoPath);
    }
  });
  $effect(() => {
    if (busyHere && dispatch.mode === "current") {
      dispatch.setMode("new");
    }
  });

  onDestroy(() => {
    dispatch.destroy();
  });

  // Repository setup hooks run shell commands from a file the working tree
  // controls, so they stay opt-in and require explicit byte-for-byte consent.
  let runHooks = $state(false);
  let hooksPreview = $state<WorktreeHooksPreview | null>(null);
  let hooksError = $state<string | null>(null);
  let hooksBusy = $state(false);
  let hooksRequestSeq = 0;
  /** The repository the new worktree would be created from (the dispatch selection). */
  let hooksRepo = $derived(dispatch.selectedRepoPath || null);
  let lastHooksRepo: string | null = untrack(() => hooksRepo);

  $effect(() => {
    const repo = hooksRepo;
    if (repo !== lastHooksRepo) {
      lastHooksRepo = repo;
      hooksRequestSeq += 1;
      runHooks = false;
      hooksPreview = null;
      hooksError = null;
      hooksBusy = false;
    }
  });

  $effect(() => {
    if (!newWorktree) {
      hooksRequestSeq += 1;
      hooksPreview = null;
      hooksError = null;
      hooksBusy = false;
    }
  });

  async function readHooksPreview() {
    const repo = hooksRepo;
    const seq = ++hooksRequestSeq;
    hooksPreview = null;
    hooksError = null;
    if (!repo || !newWorktree || !runHooks) {
      hooksBusy = false;
      return;
    }
    hooksBusy = true;
    try {
      const preview = await invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", { repoPath: repo });
      if (seq === hooksRequestSeq && hooksRepo === repo) hooksPreview = preview;
    } catch (err: unknown) {
      if (seq === hooksRequestSeq && hooksRepo === repo) {
        hooksError = err instanceof Error ? err.message : String(err);
      }
    } finally {
      if (seq === hooksRequestSeq) hooksBusy = false;
    }
  }

  async function approveHooks() {
    const repo = hooksRepo;
    const shown = hooksPreview;
    if (!repo || !shown) return;
    const seq = ++hooksRequestSeq;
    hooksBusy = true;
    hooksError = null;
    try {
      await invoke("cmd_approve_worktree_hooks", { repoPath: repo, content: shown.content });
    } catch (err: unknown) {
      if (seq === hooksRequestSeq && hooksRepo === repo) {
        hooksError = err instanceof Error ? err.message : String(err);
      }
    } finally {
      if (seq === hooksRequestSeq) hooksBusy = false;
    }
    if (seq === hooksRequestSeq && hooksRepo === repo) await readHooksPreview();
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
    void maviStore.refreshBackends();
    void maviStore.refreshHarnesses();
    void maviClient.sshHosts().then((list) => (hosts = list)).catch(() => (hosts = []));
    void dispatch.refresh();
    if (!$isolationStore.loaded && !$isolationStore.loading) {
      void loadIsolationState().catch(() => {});
    }
    if (message) fit();
    if (typeof document !== "undefined" && !document.querySelector("[data-dialog-scrim]")) {
      promptEl?.focus();
    }
  });

  let defaultForAgent = $derived(
    activeHarness.id === "claude"
      ? defaultClaudeModel
      : activeHarness.id === "codex"
        ? defaultCodexModel
        : activeHarness.id === "agy"
          ? defaultAgyModel
          : "",
  );
  let modelOverridden = $derived(model.trim() !== defaultForAgent);
  let agyModelDiffersFromDefault = $derived(
    isTerminalFallback && activeHarness.id === "agy" && model.trim() !== defaultAgyModel,
  );
  let agyHasInMemoryImage = $derived(
    isTerminalFallback && activeHarness.id === "agy" && attachments.some((a) => a.kind === "image" && !a.path),
  );
  let sendKeyLabel = $derived(
    maviPrefs.sendKey === "enter" ? "↵" : shortcutTextLabel("⌘↵", $hostPlatform.os),
  );
  let probeOk = $derived(probe?.kind === "ok" || probe?.kind === "not_a_repo");
  let hooksApprovalBlocked = $derived(
    (where === "local" || isTerminalFallback) &&
      newWorktree &&
      runHooks &&
      (hooksBusy || (hooksPreview !== null && !hooksPreview.approved)),
  );
  let ready = $derived(
    (activeHarness.available || (where === "ssh" && supportsSsh)) &&
      (message.trim().length > 0 || attachments.length > 0) &&
      !hooksApprovalBlocked &&
      (isTerminalFallback
        ? Boolean(dispatch.selectedRepoPath) && !dispatch.blockReason
        : !localContainerBlocked &&
          (mode !== "bypass" || (!bypassDisabled && acknowledged)) &&
          (where === "local"
            ? Boolean(dispatch.selectedRepoPath) && !dispatch.blockReason
            : !sshBlockedByFloor && host.trim().length > 0 && dir.trim().length > 0 && probeOk)),
  );

  $effect(() => {
    // A changed agent, host, or directory needs a fresh backend-aware probe.
    void agent;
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
        dispatch.setMode("new");
        toastStore.info(dispatch.currentOccupancy.reason ?? "This checkout is occupied, so a new worktree is required.");
      } else {
        dispatch.setMode(dispatch.mode === "new" ? "current" : "new");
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
    const agentChanged = opt.agent !== agent;
    agentChosen = true;
    harnessId = opt.agent;
    const next = findHarness(opt.agent, maviStore.harnesses);
    model = opt.model ?? seededModelFor(next.id);
    if (agentChanged) {
      effort = seededEffortFor(next.id);
    }
    if (!next.capabilities.supportsSsh || next.terminalFallback) {
      where = "local";
    }
    if (next.terminalFallback) {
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

  function switchHarness(nextId: MaviDefaultAgent) {
    if (harnessId === nextId) return;
    const next = findHarness(nextId, maviStore.harnesses);
    agentChosen = true;
    harnessId = nextId;
    model = seededModelFor(next.id);
    effort = seededEffortFor(next.id);
    if (!next.capabilities.supportsSsh || next.terminalFallback) {
      where = "local";
    }
    if (next.terminalFallback) {
      acknowledged = false;
    }
  }

  async function check() {
    probing = true;
    error = null;
    try {
      probe = await maviClient.sshProbe(host.trim(), dir.trim(), selectedBackend, selectedLauncherId);
    } catch (e) {
      error = describeError(e, "mavi");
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
      const rawDrafts = inspected.map((info) => attachmentDraftFromInfo(info, $currentRepoPath));
      const drafts = where === "ssh" ? rawDrafts.filter((d) => d.kind !== "directory") : rawDrafts;
      if (where === "ssh" && drafts.length < rawDrafts.length) {
        toastStore.warning(SSH_DIR_REJECT_MSG);
      }
      mergeIncomingAttachments(drafts, skipped);
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${describeError(e, "mavi")}`);
    }
  }

  export async function attachFiles(files: FileList | readonly File[]): Promise<void> {
    try {
      const drafts = await readBrowserFiles(files);
      mergeIncomingAttachments(drafts);
    } catch (e) {
      toastStore.warning(`Couldn't attach files: ${describeError(e, "mavi")}`);
    }
  }

  async function pickFiles() {
    if (isTauri()) {
      try {
        const picked = await maviClient.pickFiles($currentRepoPath);
        if (picked.length === 0) return;
        const rawDrafts = picked.map((info) => attachmentDraftFromInfo(info, $currentRepoPath));
        const drafts = where === "ssh" ? rawDrafts.filter((d) => d.kind !== "directory") : rawDrafts;
        if (where === "ssh" && drafts.length < rawDrafts.length) {
          toastStore.warning(SSH_DIR_REJECT_MSG);
        }
        if (drafts.length === 0) return;
        mergeIncomingAttachments(drafts);
      } catch (e) {
        toastStore.warning(`Couldn't pick files: ${describeError(e, "mavi")}`);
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

  interface LocalCheckout {
    readonly path: string;
    /** Set only when this form just created a sibling worktree, which Mavi then owns. */
    readonly created: { readonly parentRepo: string; readonly worktreePath: string; readonly branch: string } | null;
  }

  /** The branch an already-open checkout or existing worktree has checked out, if known. */
  function checkoutBranch(path: string): string | null {
    const worktree = dispatch.existingWorktrees.find((wt) => wt.info.path === path);
    if (worktree) return worktree.info.branch ?? null;
    return dispatch.openRepos.find((repo) => repo.path === path)?.branch ?? null;
  }

  async function resolveLocalCheckout(): Promise<LocalCheckout | null> {
    if (dispatch.mode === "new") {
      if (runHooks && hooksPreview && !hooksPreview.approved) {
        error = `Approve ${hooksPreview.file} or disable setup hooks before creating the worktree.`;
        return null;
      }
      const outcome = await dispatch.provisionNewWorktree(message || fallbackTitleForAttachments(attachments), {
        runHooks: runHooks && Boolean(hooksPreview?.approved),
      });
      if (!outcome.ok) {
        error = outcome.error;
        return null;
      }
      for (const notice of outcome.notices) toastStore.warning(notice);
      return {
        path: outcome.path,
        created: { parentRepo: outcome.parentRepo, worktreePath: outcome.path, branch: outcome.branch },
      };
    }
    if (dispatch.mode === "existing") {
      if (!dispatch.selectedWorktreePath) {
        error = "Select an idle worktree first.";
        return null;
      }
      return { path: dispatch.selectedWorktreePath, created: null };
    }
    const path = dispatch.selectedRepoPath || null;
    return path ? { path, created: null } : null;
  }

  async function start() {
    if (!ready || starting) return;
    starting = true;
    error = null;
    try {
      const finalMessage = message.trim();
      if (isTerminalFallback) {
        const checkout = await resolveLocalCheckout();
        if (!checkout) return;
        const repoPath = checkout.path;
        if (agyModelDiffersFromDefault && applyAgyModelAsDefault) {
          await persistAgyModelDefault(model);
        }
        if (dispatch.mode === "new") {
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
      let createdWorktree: LocalCheckout["created"] = null;
      if (where === "local") {
        const checkout = await resolveLocalCheckout();
        if (!checkout) return;
        repoPath = checkout.path;
        createdWorktree = checkout.created;
      }
      const key = await maviStore.create({
        target:
          where === "local"
            ? { kind: "local", repoPath: repoPath! }
            : { kind: "ssh", host: host.trim(), dir: dir.trim() },
        harnessId: harnessId,
        backend: selectedBackend,
        launcherId: selectedLauncherId,
        launcherLabel: selectedCapabilities?.label ?? (selectedBackend === "acp" ? selectedAgentLabel : undefined),
        mode,
        acknowledged: mode === "bypass" ? acknowledged : false,
        model: model.trim() || undefined,
        effort: agent === "claude" && effort ? effort : undefined,
        firstMessage: finalMessage,
        attachments: supportsAttachments && attachments.length > 0 ? [...attachments] : undefined,
        branch: createdWorktree?.branch ?? (where === "local" && repoPath ? checkoutBranch(repoPath) : null),
        worktree: createdWorktree
          ? {
              parentRepo: createdWorktree.parentRepo,
              worktreePath: createdWorktree.worktreePath,
              branch: createdWorktree.branch,
              ownedByMavi: true,
            }
          : undefined,
      });
      onStarted(key);
    } catch (e) {
      error = describeError(e, "mavi");
    } finally {
      starting = false;
    }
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
    class="mavi-hero gp-card gp-field-shell relative w-full rounded-2xl"
    class:mavi-hero-drop={dropActive || localDragOver}
    ondragenter={handleDragEnter}
    ondragover={handleDragOver}
    ondragleave={handleDragLeave}
    ondrop={handleDrop}
  >
    <MaviTriggerMenu
      trigger={activeTrigger}
      placement="below"
      listboxId={comboboxIds.listboxId}
      optionId={comboboxIds.optionId}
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
        <MaviAttachmentBar {attachments} root={$currentRepoPath} onRemove={removeAttachment} />
      </div>
    {/if}

    <input
      bind:this={fileInputEl}
      type="file"
      multiple
      class="hidden"
      aria-label="Attach files"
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
      {...comboboxAttrs}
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
        <!-- Harness & Model pill -->
        <div class="relative" data-mavi-start-pop={`${uid}-agent`}>
          <button
            type="button"
            bind:this={agentTriggerEl}
            class="gp-chip cursor-pointer px-2.5 py-1 text-xs gap-1.5"
            data-tone={activeHarness.available ? "neutral" : "warn"}
            aria-expanded={openPopover === "agent"}
            aria-haspopup="dialog"
            data-testid="mavi-start-agent-pill"
            onclick={() => togglePopover("agent")}
          >
            {#if harnessIconKind(agent)}
              <LauncherIcon kind={harnessIconKind(agent)!} size={13} />
            {:else}
              <Puzzle size={13} class="text-textMuted shrink-0" aria-hidden="true" />
            {/if}
            <span class="font-medium text-textPrimary">{selectedAgentLabel}</span>
            <span class="text-textMuted font-mono truncate">{model.trim() || "Default"}</span>
            {#if agent === "claude" && effort}
              <span class="text-textMuted">· {EFFORT_LABELS[effort]}</span>
            {/if}
            <ChevronDown size={11} class="text-textMuted" aria-hidden="true" />
          </button>

          <MaviPopoverDialog
            open={openPopover === "agent"}
            anchor={agentTriggerEl}
            align="start"
            inside={`[data-mavi-start-pop="${uid}-agent"]`}
            label="Agent and model"
            widthClass=""
            panelClass="mavi-harness-drawer"
            testId="mavi-harness-drawer"
            onDismiss={() => {
              if (openPopover === "agent") openPopover = null;
            }}
          >
              <div class="mavi-harness-grid">
                <!-- Left column: registered harnesses -->
                <div class="mavi-harness-col flex flex-col gap-1.5" role="listbox" aria-label="Agents">
                  <span class="gp-label px-1.5 pt-0.5">Agents</span>
                  <div class="flex flex-col gap-1 overflow-y-auto flex-1 min-h-0">
                    {#each maviStore.harnesses as item (item.id)}
                      {@const itemIcon = harnessIconKind(item.id)}
                      {@const selected = agent === item.id}
                      {@const tags = harnessCapabilityTags(item)}
                      <button
                        type="button"
                        role="option"
                        aria-selected={selected}
                        disabled={!harnessSelectable(item)}
                        data-testid={`mavi-harness-option-${item.id}`}
                        class="mavi-harness-row rounded-lg text-left flex flex-col gap-1 px-2.5 py-2"
                        class:mavi-harness-row-active={selected}
                        class:opacity-55={!item.available}
                        title={item.availabilityNote ?? item.label}
                        onclick={() => switchHarness(item.id)}
                      >
                        <div class="flex items-center gap-2 min-w-0">
                          {#if itemIcon}
                            <LauncherIcon kind={itemIcon} size={14} />
                          {:else}
                            <Puzzle size={14} class="text-textMuted shrink-0" aria-hidden="true" />
                          {/if}
                          <span class="text-xs font-medium text-textPrimary truncate flex-1">{item.label}</span>
                          {#if selected}
                            <Check size={12} class="text-accent shrink-0" aria-hidden="true" />
                          {/if}
                        </div>
                        <div class="flex flex-wrap items-center gap-1 pl-5">
                          {#if !item.available}
                            <span class="mavi-cap-tag mavi-cap-tag-muted">Unavailable</span>
                            {#if item.capabilities.supportsSsh}
                              <span
                                class="mavi-cap-tag"
                                title="Not detected in local PATH; still available on remote SSH hosts"
                              >
                                SSH only
                              </span>
                            {/if}
                          {:else}
                            {#each tags as tag (tag)}
                              <span
                                class="mavi-cap-tag"
                                class:mavi-cap-tag-accent={tag === "ACP"}
                                class:mavi-cap-tag-warn={tag === "Terminal fallback"}
                              >
                                {tag}
                              </span>
                            {/each}
                          {/if}
                        </div>
                      </button>
                    {/each}
                  </div>
                </div>

                <!-- Right column: models for active harness -->
                <div class="mavi-model-col flex flex-col gap-2 min-w-0">
                  <div class="flex items-center justify-between gap-2 px-1">
                    <span class="gp-label truncate">Models · {activeHarness.label}</span>
                    {#if activeHarness.capabilities.supportsModelCatalog && activeCatalogLauncher}
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-variant="ghost"
                        data-size="sm"
                        disabled={activeCatalogLoading}
                        aria-label="Refresh models"
                        title="Refresh model list"
                        onclick={() => void loadAgentModels(activeCatalogLauncher, true)}
                      >
                        <RefreshCw size={11} class={activeCatalogLoading ? "animate-spin" : ""} aria-hidden="true" />
                        <span>Refresh</span>
                      </button>
                    {/if}
                  </div>

                  <div class="flex flex-col gap-0.5 max-h-48 overflow-y-auto flex-1 min-h-0">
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

                    {#if activeHarness.capabilities.supportsModelCatalog}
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
                    {:else}
                      <p class="px-2.5 py-1.5 text-micro text-textMuted leading-snug">
                        This agent uses its configured default model unless you enter a custom model id below.
                      </p>
                    {/if}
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

                  {#if agent === "claude"}
                    <div class="flex flex-col gap-1.5 pt-1">
                      <div class="flex items-center justify-between gap-2 px-1">
                        <span class="gp-label">Reasoning effort</span>
                        {#if effort}
                          <button
                            type="button"
                            class="gp-btn"
                            data-variant="ghost"
                            data-size="sm"
                            onclick={() => (effort = "")}
                          >
                            Default
                          </button>
                        {/if}
                      </div>
                      <div
                        class="gp-segmented w-full"
                        data-size="sm"
                        role="group"
                        aria-label="Reasoning effort"
                        data-testid="mavi-start-effort-selector"
                      >
                        {#each EFFORT_LEVELS as level (level)}
                          <button
                            type="button"
                            class="gp-seg-btn flex-1"
                            data-active={effort === level}
                            aria-pressed={effort === level}
                            data-effort={level}
                            onclick={() => (effort = effort === level ? "" : level)}
                          >
                            {EFFORT_LABELS[level]}
                          </button>
                        {/each}
                      </div>
                    </div>
                  {/if}

                  <p class="mavi-cap-footer text-micro text-textMuted leading-snug pt-1.5">
                    {harnessCapabilitySummary(activeHarness)}
                  </p>
                </div>
            </div>
          </MaviPopoverDialog>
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
            {#if where === "ssh" && supportsSsh}
              <Server size={12} class="text-textMuted" aria-hidden="true" />
              <span class="text-textPrimary truncate max-w-36">{host.trim() || "SSH host"}</span>
            {:else}
              <Laptop size={12} class="text-textMuted" aria-hidden="true" />
              <span class="text-textPrimary truncate max-w-36">
                {dispatch.selectedRepoPath ? displayName(dispatch.selectedRepoPath) : "No repository"}
              </span>
              {#if dispatch.mode === "new" && dispatch.selectedRepoPath}
                <span class="text-accent">· new worktree</span>
              {:else if dispatch.mode === "existing" && dispatch.selectedWorktreePath}
                <span class="text-accent">· {displayName(dispatch.selectedWorktreePath)}</span>
              {/if}
            {/if}
            <ChevronDown size={11} class="text-textMuted" aria-hidden="true" />
          </button>

          <MaviPopoverDialog
            open={openPopover === "target"}
            anchor={targetTriggerEl}
            align="start"
            inside={`[data-mavi-start-pop="${uid}-target"]`}
            label="Where the agent runs"
            widthClass="w-80"
            maxHeight="min(72vh, 26rem)"
            onDismiss={() => {
              if (openPopover === "target") openPopover = null;
            }}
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
                    disabled={!supportsSsh || sshBlockedByFloor}
                    data-testid="mavi-target-ssh-btn"
                    title={!supportsSsh
                      ? isTerminalFallback
                        ? `${selectedAgentLabel} sessions run locally in the terminal dock`
                        : `${selectedAgentLabel} runs locally only`
                      : sshBlockedByFloor
                        ? `Remote SSH threads are blocked fail-closed by the active ${activeFloorPosture} isolation floor and require Native isolation or a future supervised backend.`
                        : `Run ${selectedAgentLabel} on an SSH host`}
                    onclick={chooseSsh}
                  >
                    <Server size={12} aria-hidden="true" />
                    <span>SSH host</span>
                  </button>
                </div>

                {#if sshBlockedByFloor}
                  <p class="text-micro text-warn leading-snug" data-testid="mavi-ssh-floor-blocked-note">
                    Remote SSH threads are disabled by the active <span class="font-mono">{activeFloorPosture}</span> enterprise isolation floor (requires Native isolation or a supervised backend).
                  </p>
                {/if}

                {#if where === "local"}
                  {#if dispatch.openRepos.length > 0 || dispatch.selectedRepoPath}
                    <label class="flex flex-col gap-1">
                      <span class="text-micro text-textMuted">Repository</span>
                      {#if dispatch.openRepos.length > 1}
                        <select
                          class="gp-select text-xs"
                          aria-label="Open repository"
                          value={dispatch.selectedRepoPath}
                          onchange={(e) => dispatch.selectRepo(e.currentTarget.value)}
                        >
                          {#each dispatch.openRepos as repo (repo.path)}
                            <option value={repo.path}>{repo.name}{repo.branch ? ` (${repo.branch})` : ""}</option>
                          {/each}
                        </select>
                      {:else}
                        <div class="rounded-lg bg-background/50 px-2.5 py-2 flex flex-col gap-0.5">
                          <span class="text-xs font-medium text-textPrimary truncate">{displayName(dispatch.selectedRepoPath)}</span>
                          <span class="text-micro text-textMuted font-mono truncate" title={dispatch.selectedRepoPath}>{dispatch.selectedRepoPath}</span>
                        </div>
                      {/if}
                    </label>

                    <div class="gp-segmented w-full" data-size="sm" role="group" aria-label="Checkout mode">
                      {#each [
                        { id: "current" as DispatchMode, label: "Current" },
                        { id: "existing" as DispatchMode, label: "Existing" },
                        { id: "new" as DispatchMode, label: "New worktree" },
                      ] as opt (opt.id)}
                        <button
                          type="button"
                          class="gp-seg-btn flex-1 text-micro"
                          data-active={dispatch.mode === opt.id}
                          aria-pressed={dispatch.mode === opt.id}
                          disabled={opt.id === "current" && dispatch.currentOccupancy.busy}
                          title={opt.id === "current" && dispatch.currentOccupancy.busy ? dispatch.currentOccupancy.reason ?? "Checkout is occupied" : undefined}
                          onclick={() => {
                            dispatch.setMode(opt.id);
                            if (opt.id === "new" && runHooks) void readHooksPreview();
                          }}
                        >
                          {opt.label}
                        </button>
                      {/each}
                    </div>

                    {#if dispatch.mode === "current"}
                      {#if dispatch.currentOccupancy.busy}
                        <p class="text-micro text-warning">{dispatch.currentOccupancy.reason}</p>
                      {:else}
                        <p class="text-micro text-textMuted">Runs directly in the selected repository checkout.</p>
                      {/if}
                    {:else if dispatch.mode === "existing"}
                      {#if dispatch.existingWorktrees.length > 0}
                        <label class="flex flex-col gap-1">
                          <span class="text-micro text-textMuted">Idle worktree</span>
                          <select
                            class="gp-select text-xs"
                            aria-label="Existing worktree"
                            value={dispatch.selectedWorktreePath}
                            onchange={(e) => dispatch.setWorktreePath(e.currentTarget.value)}
                          >
                            {#if dispatch.idleWorktrees.length === 0}
                              <option value="">No idle worktrees available</option>
                            {/if}
                            {#each dispatch.existingWorktrees as wt (wt.info.path)}
                              <option value={wt.info.path} disabled={!wt.idle}>
                                {wt.info.branch ?? wt.info.name}{wt.idle ? "" : " (busy)"}
                              </option>
                            {/each}
                          </select>
                        </label>
                      {:else}
                        <p class="text-micro text-textMuted">No linked worktrees found for this repository.</p>
                      {/if}
                    {:else if dispatch.mode === "new"}
                      <label class="flex flex-col gap-1">
                        <span class="text-micro text-textMuted">Base branch</span>
                        <select
                          class="gp-select text-xs"
                          aria-label="Base branch"
                          value={dispatch.startPoint ?? ""}
                          onchange={(e) => dispatch.setStartPoint(e.currentTarget.value || null)}
                        >
                          <option value="">Current HEAD</option>
                          {#each dispatch.localBranches as branch (branch.name)}
                            <option value={branch.name}>{branch.name}{branch.is_default ? " (default)" : ""}</option>
                          {/each}
                        </select>
                      </label>
                      <label class="flex flex-col gap-1">
                        <span class="text-micro text-textMuted">New branch name</span>
                        <input
                          type="text"
                          class="gp-field text-xs font-mono"
                          aria-label="Custom branch name"
                          placeholder={dispatch.worktreePlan?.branch ?? "mavi/<slug>"}
                          value={dispatch.customBranch}
                          oninput={(e) => dispatch.setCustomBranch(e.currentTarget.value)}
                        />
                      </label>
                      {#if dispatch.customBranchInvalid}
                        <p class="text-micro text-danger">Enter a valid branch name.</p>
                      {:else if dispatch.worktreePlan}
                        <p class="text-micro text-textMuted font-mono truncate" title={dispatch.worktreePlan.path}>
                          {dispatch.worktreePlan.branch} → {displayName(dispatch.worktreePlan.path)}
                        </p>
                      {/if}
                      <Checkbox
                        label="Run setup hooks (.gitpulse/hooks)"
                        description="Runs approved post_create commands in the new worktree."
                        checked={runHooks}
                        onchange={(next) => {
                          runHooks = next;
                          void readHooksPreview();
                        }}
                      />
                      {#if runHooks}
                        <div class="rounded-xl bg-surface p-2 text-micro text-textMuted" data-testid="mavi-worktree-hooks-consent">
                          {#if hooksError}
                            <p class="text-danger">{hooksError}</p>
                          {:else if hooksBusy && !hooksPreview}
                            <p>Reading the hooks file…</p>
                          {:else if !hooksPreview}
                            <p>This repository has no hooks file.</p>
                          {:else}
                            <p>
                              {hooksPreview.file} runs these shell commands in the new worktree:
                            </p>
                            <pre class="mt-1 max-h-32 overflow-auto whitespace-pre-wrap font-mono text-textPrimary">{hooksPreview.content}</pre>
                            {#if hooksPreview.approved}
                              <p class="mt-1 text-ok">Approved. Editing the file asks again.</p>
                            {:else}
                              <p class="mt-1 text-warn">Not approved: nothing runs until you approve exactly this text.</p>
                              <button
                                type="button"
                                class="gp-btn mt-1.5"
                                data-variant="primary"
                                data-size="sm"
                                data-testid="mavi-approve-hooks-btn"
                                disabled={hooksBusy}
                                onclick={() => void approveHooks()}
                              >
                                Approve these hooks
                              </button>
                            {/if}
                          {/if}
                        </div>
                      {/if}
                    {/if}
                  {:else}
                    <p class="text-meta text-textMuted">Open a repository first.</p>
                  {/if}
                {:else}
                  <p class="text-meta text-textMuted">Configure host, directory, and connection check below the composer.</p>
                {/if}
            </div>
          </MaviPopoverDialog>
        </div>

        <!-- Mode pill (structured Mavi backends: Claude Code, Codex, ACP) -->
        {#if isStructuredAgent}
          <MaviModePicker
            {mode}
            place="below"
            requireBypassAck={false}
            remote={where === "ssh"}
            {bypassDisabled}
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
          disabled={!supportsAttachments}
          aria-label="Attach files"
          title={supportsAttachments ? "Attach files (/attach)" : `${selectedAgentLabel} does not support file attachments yet`}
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
          <span class="text-xs font-mono leading-none" aria-hidden="true">&amp;</span>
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
    <p class="gp-notice text-meta w-full mx-0" data-tone="danger" role="alert">{error}</p>
  {/if}

  {#if localContainerBlocked}
    <p class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status" data-testid="mavi-container-posture-notice">
      Isolation posture is set to Container. Local Mavi threads cannot launch inside a container yet — open a containerized terminal lane for this repository instead.
    </p>
  {/if}

  {#if !activeHarness.available && !(where === "ssh" && supportsSsh)}
    <p class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
      {activeHarness.label} is unavailable: {activeHarness.availabilityNote ?? "CLI not found on PATH."}
    </p>
  {/if}

  {#if where === "ssh" && supportsSsh}
    <div class="mavi-ssh gp-card w-full flex flex-col gap-2.5 px-3.5 py-3 rounded-xl">
      <div class="flex items-center justify-between gap-2">
        <span class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
          <Server size={12} class="text-textMuted" aria-hidden="true" />
          <span>{selectedAgentLabel} remote target</span>
        </span>
        <span class="gp-chip text-micro" data-kind="label" data-tone="neutral">SSH</span>
      </div>
      {#if supportsAttachments && attachments.some((a) => a.kind !== "image")}
  {#if hooksApprovalBlocked && openPopover !== "target" && hooksPreview && !hooksPreview.approved}
    <div class="gp-notice text-meta w-full mx-0 flex flex-wrap items-center justify-between gap-2" data-tone="warn" role="status">
      <span>Setup hooks in <span class="font-mono">{hooksPreview.file}</span> require approval before starting.</span>
      <button type="button" class="gp-btn" data-size="sm" data-variant="primary" onclick={() => togglePopover("target")}>
        Review &amp; approve hooks
      </button>
    </div>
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
        Remote threads use Plan only, Ask first, or Edit files, and restore prior turns on resume. Uses your ssh config, keys and known hosts.
      </p>
    </div>
  {/if}

  {#if isTerminalFallback}
    <div class="w-full flex flex-col items-center gap-2">
      {#if agyHasInMemoryImage}
        <p class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
          Clipboard images without a file path can't be sent directly to Antigravity; save the image to a file first.
        </p>
      {/if}
      <p class="text-meta text-textMuted flex items-center gap-1.5">
        <LauncherIcon kind="agy" size={12} />
        <span>{activeHarness.availabilityNote ?? "Starts an Antigravity session in the terminal dock"}</span>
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

  {#if mode === "bypass" && isStructuredAgent && where === "local" && !bypassDisabled}
    <div class="gp-notice w-full mx-0" data-tone="danger">
      <Checkbox
        label="I understand the agent will run any command and edit any file without asking."
        checked={acknowledged}
        onchange={(next) => (acknowledged = next)}
      />
    </div>
  {/if}

  {#if dispatch.targetOccupancy.busy && !newWorktree && (where === "local" || isTerminalFallback)}
    <div class="gp-notice text-meta w-full mx-0" data-tone="warn" role="status">
      {dispatch.targetOccupancy.reason} Switch to an idle worktree or create a new worktree to keep changes isolated.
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
    padding: 2px 2px 8px;
    -webkit-text-fill-color: rgb(var(--c-text));
  }
  .mavi-hero-input::placeholder {
    color: rgb(var(--c-text-faint));
    -webkit-text-fill-color: rgb(var(--c-text-faint));
  }
  /* The drawer panel is rendered by MaviPopoverDialog, outside this component's scope. */
  :global(.mavi-harness-drawer) {
    width: min(33.75rem, calc(100vw - 24px));
    padding: 0;
    overflow: hidden;
  }
  .mavi-harness-grid {
    display: grid;
    grid-template-columns: minmax(12rem, 15rem) minmax(0, 1fr);
    max-height: min(72vh, 25rem);
  }
  .mavi-harness-col {
    padding: 10px;
    border-right: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-background) / 0.35);
    min-height: 0;
  }
  .mavi-model-col {
    padding: 10px;
    min-height: 0;
  }
  .mavi-harness-row {
    border: 1px solid transparent;
    transition: background-color var(--gp-dur-fast) var(--gp-ease-effect), border-color var(--gp-dur-fast) var(--gp-ease-effect);
    cursor: pointer;
  }
  .mavi-harness-row:hover:not(:disabled) {
    background: rgb(var(--c-surface-hover) / 0.75);
  }
  .mavi-harness-row:disabled {
    cursor: not-allowed;
  }
  .mavi-harness-row-active {
    background: rgb(var(--c-surface-hover) / 0.9);
    border-color: rgb(var(--c-accent) / 0.35);
  }
  .mavi-cap-tag {
    display: inline-flex;
    align-items: center;
    padding: 1px 6px;
    border-radius: var(--gp-r-sm);
    font-size: var(--text-micro);
    line-height: 1.35;
    color: rgb(var(--c-text-muted));
    background: rgb(var(--c-surface) / 0.85);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-cap-tag-accent {
    color: rgb(var(--c-accent));
    border-color: rgb(var(--c-accent) / 0.35);
    background: rgb(var(--c-accent) / 0.1);
  }
  .mavi-cap-tag-warn {
    color: rgb(var(--c-warn));
    border-color: rgb(var(--c-warn) / 0.35);
    background: rgb(var(--c-warn) / 0.1);
  }
  .mavi-cap-tag-muted {
    color: rgb(var(--c-text-faint));
  }
  .mavi-cap-footer {
    border-top: 1px solid var(--gp-edge-soft);
  }
  @media (max-width: 560px) {
    .mavi-harness-grid {
      grid-template-columns: minmax(0, 1fr);
    }
    .mavi-harness-col {
      border-right: 0;
      border-bottom: 1px solid var(--gp-edge-soft);
    }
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
