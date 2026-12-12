<script lang="ts">
  /**
   * Starts a thread from a single elevated composer hero sitting on the calm
   * canvas. Inline triggers (`/`, `@`, `&`) complete commands, repository files,
   * and agents/models directly at the caret, while anchored popovers in the
   * card toolbar hold agent/model, target, and permission mode choices.
   */
  import { onMount, tick, untrack } from "svelte";
  import {
    AtSign,
    Check,
    ChevronDown,
    CircleCheck,
    Laptop,
    LoaderCircle,
    Paperclip,
    Plug,
    RefreshCw,
    RotateCcw,
    Server,
    Slash,
    TriangleAlert,
  } from "@lucide/svelte";
  import { MAVI_SSH_MODES, maviClient, type MaviModeId, type Probe } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import { maviPrefs, type MaviDefaultAgent } from "../../mavi/prefs.svelte";
  import { classifyMaviLaunchError, type MaviLaunchError } from "../../mavi/launchErrors";
  import { listCustomLaunchers, type CustomLauncherProfile } from "../../settings/platformOps";
  import { requestRepositoryTrust } from "../../repos/repositoryTrust";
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
    onCancel?: () => void;
    onOpenCustomize?: () => void;
    /** The start of the first message, from a request elsewhere in the app. */
    prefill?: string;
    preferWorktree?: boolean;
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

  function seededMode(): MaviModeId {
    try {
      return (effectiveMode(agentDefaults().defaults, "claude") ?? "ask") as MaviModeId;
    } catch {
      return "ask";
    }
  }
  function seededModelFor(kind: MaviDefaultAgent): string {
    if (kind === "acp") return "";
    try {
      return modelChoiceOf(agentDefaults().defaults, kind).model ?? "";
    } catch {
      return "";
    }
  }

  let defaultClaudeModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "claude").model ?? "");
  let defaultCodexModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "codex").model ?? "");
  let defaultAgyModel = $derived(modelChoiceOf($agentDefaultsStore.defaults, "agy").model ?? "");

  let acpLaunchers = $state<CustomLauncherProfile[]>([]);
  let selectedLauncherId = $state("");
  let selectedAcpLauncher = $derived(
    acpLaunchers.find((p) => p.id === selectedLauncherId) ?? null,
  );

  async function refreshAcpLaunchers() {
    try {
      const profiles = (await listCustomLaunchers()).filter((p) => p.mode === "acp");
      acpLaunchers = profiles;
      if (profiles.length > 0 && !profiles.some((p) => p.id === selectedLauncherId)) {
        selectedLauncherId = profiles[0]!.id;
      } else if (profiles.length === 0) {
        selectedLauncherId = "";
      }
    } catch {
      acpLaunchers = [];
    }
  }

  let agentChosen = false;
  let agent = $state<MaviDefaultAgent>(untrack(() => initialAgent ?? maviPrefs.defaultAgent));
  $effect(() => {
    const pref = maviPrefs.defaultAgent;
    if (!initialAgent && !agentChosen) {
      agent = pref;
      if (pref !== "claude" && untrack(() => where) === "ssh") where = "local";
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
    if (openPopover === "agent") {
      ensureAgentCatalogs();
      void refreshAcpLaunchers();
    }
  }

  function openAgentSwitcher() {
    openPopover = "agent";
    ensureAgentCatalogs();
    void refreshAcpLaunchers();
  }

  // Trigger menu state (`/`, `@`, `&`)
  let triggerSuppressed = $state(false);
  let selectedIndex = $state(0);
  let lastTriggerSignature = "";

  let repoFiles = $state<readonly string[]>([]);
  let repoFilesLoading = $state(false);
  let loadedRepoFor = "";

  function ensureRepoFiles() {
    const repo = $currentRepoPath;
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
    agent === "codex"
      ? codexCatalogModels.map((entry) => ({
          id: `codex:${entry.id}`,
          model: entry.id,
          label: entry.label?.trim() || entry.id,
        }))
      : agent === "acp"
        ? []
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
  let newWorktree = $state(untrack(() => preferWorktree));
  $effect(() => {
    if (busyHere) newWorktree = true;
  });

  let starting = $state(false);
  let trusting = $state(false);
  let error = $state<string | null>(null);
  let launchError = $state<MaviLaunchError | null>(null);
  let pendingWorktreePath = $state<string | null>(null);

  $effect(() => {
    void $currentRepoPath;
    if (!newWorktree) pendingWorktreePath = null;
  });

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
    void refreshAcpLaunchers();
    if (message) fit();
    if (typeof document !== "undefined" && !document.querySelector("[data-dialog-scrim]")) {
      promptEl?.focus();
    }
  });

  let defaultForAgent = $derived(
    agent === "claude"
      ? defaultClaudeModel
      : agent === "codex"
        ? defaultCodexModel
        : agent === "agy"
          ? defaultAgyModel
          : "",
  );
  let agentDisplayLabel = $derived(
    agent === "agy"
      ? "Antigravity"
      : agent === "codex"
        ? "Codex"
        : agent === "acp"
          ? selectedAcpLauncher?.label ?? "ACP"
          : "Claude Code",
  );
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
        : (mode !== "bypass" || acknowledged) &&
          (agent !== "acp" || Boolean(selectedLauncherId)) &&
          (where === "local" ? !!$currentRepoPath : host.trim().length > 0 && dir.trim().length > 0 && probeOk)),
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
        newWorktree = true;
        toastStore.info("Another Mavi thread is working in this repository, so a new worktree is required.");
      } else {
        newWorktree = !newWorktree;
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

  function switchAgent(nextAgent: MaviDefaultAgent, launcherId?: string) {
    if (agent === nextAgent && (nextAgent !== "acp" || launcherId === selectedLauncherId)) return;
    agentChosen = true;
    agent = nextAgent;
    if (nextAgent === "acp") {
      selectedLauncherId = launcherId ?? (selectedLauncherId || acpLaunchers[0]?.id || "");
      model = "";
    } else {
      model = seededModelFor(nextAgent);
    }
    if (nextAgent !== "claude") {
      where = "local";
    }
    if (nextAgent === "agy") {
      acknowledged = false;
    }
    if (launchError?.kind === "missing_cli") {
      launchError = null;
      error = null;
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
    launchError = null;
    let attemptedRepoPath: string | null = where === "local" ? ($currentRepoPath ?? null) : null;
    try {
      const finalMessage = message.trim();
      if (agent === "agy") {
        let repoPath = $currentRepoPath;
        if (!repoPath) return;
        if (agyModelDiffersFromDefault && applyAgyModelAsDefault) {
          await persistAgyModelDefault(model);
        }
        if (newWorktree) {
          repoPath = pendingWorktreePath ?? (await createWorktree(repoPath));
          if (!repoPath) return;
          pendingWorktreePath = repoPath;
          await repoStore.trustRepo(repoPath);
          await repoStore.openRepo(repoPath, { activate: true });
        }
        const launchPrompt = formatAttachmentsForPlainPrompt(finalMessage, attachments, repoPath);
        const opened = terminalLaunchRequests.request(repoPath, "agy", launchPrompt);
        repoStore.setTerminalOpen(true);
        await opened;
        pendingWorktreePath = null;
        message = "";
        attachments = [];
        caret = 0;
        onCancel?.();
        return;
      }

      let repoPath = $currentRepoPath;
      if (where === "local" && newWorktree && repoPath) {
        repoPath = pendingWorktreePath ?? (await createWorktree(repoPath));
        if (!repoPath) return;
        pendingWorktreePath = repoPath;
      }
      attemptedRepoPath = where === "local" ? (repoPath ?? null) : null;
      const key = await maviStore.create({
        target:
          where === "local"
            ? { kind: "local", repoPath: repoPath! }
            : { kind: "ssh", host: host.trim(), dir: dir.trim() },
        mode,
        acknowledged: mode === "bypass" ? acknowledged : false,
        model: model.trim() || undefined,
        backend: agent,
        launcherId: agent === "acp" ? selectedLauncherId || undefined : undefined,
        firstMessage: finalMessage,
        attachments: attachments.length > 0 ? [...attachments] : undefined,
      });
      pendingWorktreePath = null;
      onStarted(key);
    } catch (e) {
      const classified = classifyMaviLaunchError(e, attemptedRepoPath);
      launchError = classified;
      error = classified.message;
    } finally {
      starting = false;
    }
  }

  /** Prompts native repository trust approval and retries the launch with the saved draft. */
  async function trustAndRetry() {
    if (trusting || starting || launchError?.kind !== "repository_trust_required") return;
    const targetPath = launchError.path ?? pendingWorktreePath ?? $currentRepoPath;
    if (!targetPath) return;
    trusting = true;
    try {
      const approved = await requestRepositoryTrust(targetPath, "Trust Repository", undefined, {
        offerExtension: false,
      });
      if (!approved) return;
      launchError = null;
      error = null;
      trusting = false;
      await start();
    } catch (e) {
      const classified = classifyMaviLaunchError(e, targetPath);
      launchError = classified;
      error = classified.message;
    } finally {
      trusting = false;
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
            {#if agent === "acp"}
              <Plug size={13} class="text-accent shrink-0" aria-hidden="true" />
            {:else}
              <LauncherIcon kind={agent} size={13} />
            {/if}
            <span class="font-medium text-textPrimary">{agentDisplayLabel}</span>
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
              class="mavi-start-popover fixed gp-menu w-80"
              style:z-index={LAYERS.MENU}
              role="dialog"
              aria-label="Agent and model"
            >
              <div class="p-2.5 flex flex-col gap-2.5">
                <div class="gp-segmented w-full" data-size="sm" role="group" aria-label="Agent">
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1 whitespace-nowrap"
                    data-active={agent === "claude"}
                    aria-pressed={agent === "claude"}
                    onclick={() => switchAgent("claude")}
                  >
                    <LauncherIcon kind="claude" size={12} />
                    <span>Claude</span>
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1 whitespace-nowrap"
                    data-active={agent === "codex"}
                    aria-pressed={agent === "codex"}
                    onclick={() => switchAgent("codex")}
                  >
                    <LauncherIcon kind="codex" size={12} />
                    <span>Codex</span>
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn flex-1 inline-flex items-center justify-center gap-1 whitespace-nowrap"
                    data-active={agent === "agy"}
                    aria-pressed={agent === "agy"}
                    onclick={() => switchAgent("agy")}
                  >
                    <LauncherIcon kind="agy" size={12} />
                    <span>Antigravity</span>
                  </button>
                </div>

                {#if acpLaunchers.length > 0 || agent === "acp"}
                  <div class="flex flex-col gap-1">
                    <span class="gp-label px-1">ACP Launchers</span>
                    {#if acpLaunchers.length > 0}
                      <div class="flex flex-col gap-0.5 max-h-32 overflow-y-auto">
                        {#each acpLaunchers as profile (profile.id)}
                          {@const isSelected = agent === "acp" && selectedLauncherId === profile.id}
                          <button
                            type="button"
                            class="gp-menu-item justify-between"
                            class:bg-surfaceHover={isSelected}
                            data-testid={`mavi-acp-launcher-${profile.id}`}
                            onclick={() => {
                              switchAgent("acp", profile.id);
                              openPopover = null;
                            }}
                          >
                            <span class="inline-flex items-center gap-1.5 min-w-0 flex-1">
                              <Plug size={12} class="text-textMuted shrink-0" aria-hidden="true" />
                              <span class="truncate text-xs text-textPrimary">{profile.label}</span>
                              <span class="truncate text-micro font-mono text-textMuted">{profile.binary}</span>
                            </span>
                            {#if isSelected}<Check size={12} class="text-accent shrink-0" aria-hidden="true" />{/if}
                          </button>
                        {/each}
                      </div>
                    {:else}
                      <p class="px-2.5 py-1.5 text-micro text-textMuted">
                        No ACP custom launchers configured. Add one in Settings → Tools.
                      </p>
                    {/if}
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
                      onclick={() => {
                        if (agent !== "acp") void loadAgentModels(agent, true);
                      }}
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
                {/if}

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
                    disabled={agent !== "claude"}
                    title={agent === "agy"
                      ? "Antigravity sessions run locally in the terminal dock"
                      : agent !== "claude"
                        ? "Codex and ACP Mavi threads run locally in this repository"
                        : "Run on an SSH host"}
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

        <!-- Mode pill (Mavi native threads: Claude Code, Codex, ACP) -->
        {#if agent !== "agy"}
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

  {#if launchError?.kind === "repository_trust_required"}
    <div
      class="mavi-recovery-banner gp-notice gp-notice-error w-full mx-0 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
      role="alert"
      data-testid="mavi-trust-recovery-banner"
    >
      <div class="flex items-start gap-2.5 min-w-0">
        <TriangleAlert size={15} class="text-danger mt-0.5 shrink-0" aria-hidden="true" />
        <div class="flex flex-col gap-0.5 min-w-0">
          <p class="text-xs font-medium text-textPrimary">Repository approval required</p>
          <p class="text-meta text-textMuted leading-snug">
            This repository is open in read-only mode. Approve trust to start a Mavi agent session.
          </p>
        </div>
      </div>
      <div class="flex items-center gap-2 shrink-0 self-end sm:self-center">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-mavi-start-pop={`${uid}-agent`}
          data-testid="mavi-switch-agent"
          onclick={openAgentSwitcher}
        >
          Switch agent
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          disabled={trusting || starting}
          data-testid="mavi-trust-repository"
          onclick={() => void trustAndRetry()}
        >
          {#if trusting}<LoaderCircle size={12} class="animate-spin" aria-hidden="true" />{/if}
          <span>Trust this repository</span>
        </button>
      </div>
    </div>
  {:else if launchError?.kind === "missing_cli"}
    <div
      class="mavi-recovery-banner gp-notice gp-notice-error w-full mx-0 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
      role="alert"
      data-testid="mavi-missing-cli-banner"
    >
      <div class="flex items-start gap-2.5 min-w-0">
        <TriangleAlert size={15} class="text-danger mt-0.5 shrink-0" aria-hidden="true" />
        <div class="flex flex-col gap-0.5 min-w-0">
          <p class="text-xs font-medium text-textPrimary">Agent CLI unavailable</p>
          <p class="text-meta text-textMuted leading-snug break-words">{launchError.message}</p>
        </div>
      </div>
      <div class="flex items-center gap-2 shrink-0 self-end sm:self-center">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-mavi-start-pop={`${uid}-agent`}
          data-testid="mavi-switch-agent"
          onclick={openAgentSwitcher}
        >
          Switch agent
        </button>
      </div>
    </div>
  {:else if error}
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

  {#if mode === "bypass" && agent !== "agy"}
    <div class="gp-notice w-full mx-0" data-tone="danger">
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
