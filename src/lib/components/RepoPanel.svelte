<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import type { ViewLoader } from "./LazyView.svelte";

  const loadCodeViewer: ViewLoader = () => import("./files/CodeViewer.svelte");
</script>

<script lang="ts">
  /**
   * Remotes, submodules and the stash stack in one place.
   *
   * These three answer the questions a Git client is otherwise silent about:
   * where does this repository push to, why are these folders empty, and what
   * did I put aside and forget. Each section loads on demand and reports its
   * own failure rather than failing the pane — a broken `.gitmodules` must not
   * hide the remote list.
   */
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { ipcErrorKind } from "../ipc/invoke";
  import { toastStore } from "../stores/toastStore";
  import type { DiffPayload } from "../stores/repoStore";
  import LazyView from "./LazyView.svelte";

  let { embedded = false }: { embedded?: boolean } = $props();
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { formatError } from "../ui/formatError";
  import { reportPanelError } from "../diagnostics/report";
  import Checkbox from "./Checkbox.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import Cloud from "@lucide/svelte/icons/cloud";
  import Package from "@lucide/svelte/icons/package";
  import Archive from "@lucide/svelte/icons/archive";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import Loader2 from "@lucide/svelte/icons/loader-2";
  import Plus from "@lucide/svelte/icons/plus";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import Download from "@lucide/svelte/icons/download";
  import Upload from "@lucide/svelte/icons/upload";
  import SlidersHorizontal from "@lucide/svelte/icons/sliders-horizontal";
  import EyeOff from "@lucide/svelte/icons/eye-off";
  import FolderTree from "@lucide/svelte/icons/folder-tree";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import HardDrive from "@lucide/svelte/icons/hard-drive";
  import Lock from "@lucide/svelte/icons/lock";
  import LockOpen from "@lucide/svelte/icons/lock-open";
  import { identityProblem } from "../repos/gitPreflight";
  import {
    describeLfsStatus,
    lfsForceUnlockConsequence,
    lfsUntrackConsequence,
    validateLfsPath,
    validateLfsPattern,
    type LfsLocksReport,
    type LfsStatusReport,
  } from "../repos/lfs";
  import {
    CURATED_SELECT_SETTINGS,
    describeGitExclude,
    describeRepoConfig,
    effectiveConfigEntry,
    localConfigEntry,
    scopeBadgeLabel,
    type ConfigEntry,
  } from "../repos/repoConfig";
  import { DEFAULT_AUTO_FETCH_MINUTES, MAX_AUTO_FETCH_MINUTES, MIN_AUTO_FETCH_MINUTES } from "../repos/autoFetch";
  import {
    describeRemotes,
    hasSplitUrls,
    isDestructiveRemoteChange,
    MAX_FETCH_DEEPEN,
    nextPruneTagsStep,
    parseFetchDeepen,
    pruneTagsConsequence,
    remoteChangeConsequence,
    remoteHost,
    validateRemoteName,
    validateRemoteUrl,
    type FetchOptions,
    type PruneTagsPreview,
    type PushOptions,
    type RemoteChange,
    type RemoteInfo,
  } from "../repos/remotes";
  import {
    canDeinit,
    canInitialize,
    canSync,
    blockedInitializeReason,
    describeSubmodules,
    initializableSubmodules,
    canUpdateFromRemote,
    isDestructiveSubmoduleChange,
    needsAttention,
    sortSubmodules,
    submoduleAddProblem,
    submoduleChangeConsequence,
    submoduleStateExplanation,
    submoduleStateLabel,
    type SubmoduleChange,
    type SubmoduleInfo,
  } from "../repos/submodules";
  import {
    isDestructiveStashAction,
    isStaleStackError,
    stashActionConsequence,
    stashActionLabel,
    stashSubtitle,
    stashTitle,
    stashEntryKey,
    STASH_ACTIONS,
    type StashAction,
    type StashEntry,
  } from "../repos/stash";
  import { BACKUPS_STAY, backupTitle, broughtBackNotice, clearedNotice, clearQuestion, removalLine, STASH_BACKUPS, type StashBackup, type StashBackups } from "../repos/stashBackup";
  import {
    describeSparseCheckout,
    EMPTY_SPARSE_STATUS,
    parseSparsePathInput,
    sparseDisableConsequence,
    sparseSwitchToConeConsequence,
    type SparseCheckoutStatus,
  } from "../repos/sparseCheckout";
  import { askConfirm } from "../stores/modalStore";

  let remotes = $state<RemoteInfo[]>([]);
  let remotesError = $state<string | null>(null);
  let remotesLoaded = $state(false);
  let remotesTruncated = $state(false);

  let submodules = $state<SubmoduleInfo[]>([]);
  let submodulesError = $state<string | null>(null);
  let submodulesLoaded = $state(false);
  let submodulesTruncated = $state(false);

  let configEntries = $state<ConfigEntry[]>([]);
  let configError = $state<string | null>(null);
  let configLoaded = $state(false);
  let identityNameDraft = $state("");
  let identityEmailDraft = $state("");
  let identityNameSaved = $state("");
  let identityEmailSaved = $state("");
  let identityError = $state<string | null>(null);

  let excludeSaved = $state("");
  let excludeDraft = $state("");
  let excludeError = $state<string | null>(null);
  let excludeLoaded = $state(false);
  const excludeDirty = $derived(excludeDraft !== excludeSaved);

  let sparseStatus = $state<SparseCheckoutStatus>({ ...EMPTY_SPARSE_STATUS, paths: [] });
  let sparseError = $state<string | null>(null);
  let sparseLoaded = $state(false);
  let sparsePathInput = $state("");
  let sparseInputError = $state<string | null>(null);
  let lfsStatus = $state<LfsStatusReport | null>(null);
  let lfsError = $state<string | null>(null);
  let lfsLoaded = $state(false);
  let lfsTrackPattern = $state("");
  let lfsTrackLockable = $state(false);
  let lfsTrackError = $state<string | null>(null);
  let lfsLocks = $state<LfsLocksReport | null>(null);
  let lfsLocksLoaded = $state(false);
  let lfsLocksLoading = $state(false);
  let lfsLocksError = $state<string | null>(null);
  let lfsLockPath = $state("");
  let lfsLockError = $state<string | null>(null);
  let lfsLocksGuard: AsyncGuard | null = null;

  let busy = $state<string | null>(null);
  let stashMessage = $state("");
  let includeUntracked = $state(true);
  let keepIndex = $state(false);
  let stagedOnly = $state(false);
  /** Stash only the ticked paths instead of the whole working tree. */
  let stashSelectedOnly = $state(false);
  let stashPaths = $state<string[]>([]);
  /** Bring staged changes back staged on Apply and Pop. Off is what Git does. */
  let restoreIndex = $state(false);
  /** The entry whose new-branch form is open. */
  let branchingKey = $state<string | null>(null);
  let stashBranchName = $state("");
  /** Selection lists past this are not rendered; stash the whole tree instead. */
  const STASH_PICKER_LIMIT = 500;
  type PullStrategy = "config" | "merge" | "rebase";
  let pullStrategy = $state<PullStrategy>("config");
  let pullRebaseConfig = $state<string | null>(null);
  let pushFollowTags = $state(false);
  let pushAtomic = $state(false);
  let fetchRemote = $state("");
  let fetchPrune = $state(true);
  let fetchTags = $state(false);
  let pruneTagsTicked = $state(false);
  /** Never on for all remotes: each would delete the tags only another one has. */
  const fetchPruneTags = $derived(pruneTagsTicked && fetchRemote !== "");
  let fetchDeepen = $state("");
  let fetchUnshallow = $state(false);
  // `git fetch --all` drops depth options instead of passing them to each remote.
  const fetchDepthAvailable = $derived(fetchRemote !== "");
  const parsedFetchDeepen = $derived(
    fetchUnshallow || !fetchDepthAvailable ? null : parseFetchDeepen(fetchDeepen),
  );
  const fetchDeepenInvalid = $derived(parsedFetchDeepen === "invalid");
  let autoFetchOn = $state(false);
  let autoFetchMinutes = $state(DEFAULT_AUTO_FETCH_MINUTES);
  // Identity-compared, so the path list is rebuilt when the statuses change,
  // not on every commit-message keystroke.
  const panelStatuses = $derived($repoStore.statuses);
  const changedPaths = $derived([...new Set(panelStatuses.map((status) => status.path))]);
  let previewKey = $state<string | null>(null);
  let preview = $state<DiffPayload | null>(null);
  let previewError = $state<string | null>(null);
  let previewGuard: AsyncGuard | null = null;
  /**
   * Two-stage confirm for the actions that can lose work.
   *
   * Held as a structured value rather than a composed string key: matching an
   * armed entry by string suffix would arm the wrong row if one object id
   * happened to end with another, and parsing the action back out of a key is
   * a decode step that can silently disagree with what was encoded.
   */
  type Armed =
    | { kind: "stash"; key: string; action: StashAction; entryKey: string }
    | { kind: "remote"; key: string; change: RemoteChange }
    | { kind: "prune-tags"; key: "fetch-prune-tags"; preview: PruneTagsPreview }
    | { kind: "submodule"; key: string; change: SubmoduleChange }
    | { kind: "sparse-disable"; key: "sparse-disable" }
    | { kind: "sparse-cone-switch"; key: "sparse-cone-switch"; paths: string[] }
    | { kind: "lfs-untrack"; key: string; pattern: string }
    | { kind: "lfs-force-unlock"; key: string; id: string; path: string };
  let armed = $state<Armed | null>(null);
  /** The tags on show for confirmation, while they still match the options above them. */
  const shownPruneTags = $derived(
    armed?.kind === "prune-tags" && fetchPruneTags && armed.preview.remote === fetchRemote
      ? armed.preview
      : null,
  );

  let addName = $state("");
  let addUrl = $state("");
  let addError = $state<string | null>(null);
  let addSubUrl = $state("");
  let addSubPath = $state("");
  let addSubBranch = $state("");
  let addSubError = $state<string | null>(null);
  let editingSubBranch = $state<string | null>(null);
  let editSubBranchValue = $state("");
  let editSubBranchError = $state<string | null>(null);
  let editingSubUrl = $state<string | null>(null);
  let editSubUrlValue = $state("");
  let editSubUrlSync = $state(true);
  let editSubUrlError = $state<string | null>(null);
  let editingRemote = $state<string | null>(null);
  let editUrl = $state("");
  let editError = $state<string | null>(null);
  let editPush = $state(false);
  let editDropCredentials = $state(false);
  let renamingRemote = $state<string | null>(null);
  let renameTo = $state("");
  let renameError = $state<string | null>(null);

  let guard: AsyncGuard | null = null;

  const repoPath = $derived($currentRepoPath);
  // The stash stack rides the session snapshot, so it is already refreshed by
  // every mutation and watcher event — no separate load or staleness here.
  const stashEntries = $derived($repoStore.stashEntries);
  const stashFailed = $derived($repoStore.stashFailed);
  let stashBackups = $state<StashBackups>({ backups: [], truncated: false });
  let stashBackupsError = $state<string | null>(null);

  // Keyed on the repository alone; everything below runs untracked, so the
  // store's other publishes neither reset the panel nor reload it.
  $effect(() => {
    const path = repoPath;
    untrack(() => resetForRepository(path));
  });
  function resetForRepository(path: string | null) {
    armed = null;
    previewGuard?.cancel();
    previewKey = null;
    preview = null;
    previewError = null;
    addName = "";
    addUrl = "";
    addError = null;
    editingRemote = null;
    editUrl = "";
    editError = null;
    editPush = false;
    editDropCredentials = false;
    renamingRemote = null;
    renameTo = "";
    renameError = null;
    addSubUrl = "";
    addSubPath = "";
    addSubBranch = "";
    addSubError = null;
    editingSubBranch = null;
    editSubBranchValue = "";
    editSubBranchError = null;
    editingSubUrl = null;
    editSubUrlValue = "";
    editSubUrlSync = true;
    editSubUrlError = null;
    stashMessage = "";
    includeUntracked = true;
    keepIndex = false;
    stagedOnly = false;
    stashSelectedOnly = false;
    stashPaths = [];
    restoreIndex = false;
    branchingKey = null;
    stashBranchName = "";
    stashBackups = { backups: [], truncated: false };
    stashBackupsError = null;
    pullStrategy = "config";
    pullRebaseConfig = null;
    pushFollowTags = false;
    pushAtomic = false;
    fetchRemote = "";
    fetchPrune = true;
    fetchTags = false;
    pruneTagsTicked = false;
    fetchDeepen = "";
    fetchUnshallow = false;
    identityNameDraft = "";
    identityEmailDraft = "";
    identityNameSaved = "";
    identityEmailSaved = "";
    identityError = null;
    excludeSaved = "";
    excludeDraft = "";
    excludeError = null;
    excludeLoaded = false;
    configEntries = [];
    configError = null;
    configLoaded = false;
    sparseStatus = { ...EMPTY_SPARSE_STATUS, paths: [] };
    sparseError = null;
    sparseLoaded = false;
    sparsePathInput = "";
    sparseInputError = null;
    lfsLocksGuard?.cancel();
    lfsStatus = null;
    lfsError = null;
    lfsLoaded = false;
    lfsTrackPattern = "";
    lfsTrackLockable = false;
    lfsTrackError = null;
    lfsLocks = null;
    lfsLocksLoaded = false;
    lfsLocksLoading = false;
    lfsLocksError = null;
    lfsLockPath = "";
    lfsLockError = null;
    const setting = path ? repoStore.autoFetchSetting(path) : null;
    autoFetchOn = setting?.enabled ?? false;
    autoFetchMinutes = setting?.minutes ?? DEFAULT_AUTO_FETCH_MINUTES;
    if (!path) {
      guard?.cancel();
      remotes = [];
      submodules = [];
      remotesLoaded = false;
      submodulesLoaded = false;
      remotesError = null;
      remotesTruncated = false;
      submodulesError = null;
      submodulesTruncated = false;
      return;
    }
    void load();
  }

  $effect(() => () => { guard?.cancel(); previewGuard?.cancel(); lfsLocksGuard?.cancel(); });

  async function previewStash(entry: StashEntry) {
    const key = stashEntryKey(entry);
    previewGuard?.cancel();
    preview = null;
    previewError = null;
    if (previewKey === key) { previewKey = null; return; }
    previewKey = key;
    const active = createAsyncGuard();
    previewGuard = active;
    try {
      const payload = await repoStore.stashShow(entry.oid);
      if (active.isLive()) preview = payload;
    } catch (error) {
      if (active.isLive()) previewError = formatError(error);
    }
  }

  async function saveStash() {
    const path = repoPath;
    const message = stashMessage;
    await run("stash-save", async () => {
      const onlySelected = stashSelectedOnly && !stagedOnly;
      const paths = onlySelected ? stashPaths.filter((p) => changedPaths.includes(p)) : [];
      if (onlySelected && paths.length === 0) {
        return { ok: false, error: "Tick at least one file to stash, or stash the whole working tree." };
      }
      const outcome = await repoStore.stashSave(message.trim() || undefined, {
        ...(stagedOnly
          ? { include_untracked: false, keep_index: false, paths: [], staged_only: true }
          : { include_untracked: includeUntracked, keep_index: keepIndex, paths }),
      });
      // What a staged stash has to say about what it left.
      if (stagedOnly && outcome.ok && typeof outcome.output === "string" && outcome.output) toastStore.info(outcome.output);
      if (outcome.ok && repoPath === path && stashMessage === message) stashMessage = "";
      if (outcome.ok && repoPath === path) stashPaths = [];
      return outcome;
    });
  }

  async function pull() {
    const rebase = pullStrategy === "config" ? undefined : pullStrategy === "rebase";
    await run("pull", () => repoStore.pull(undefined, undefined, rebase));
  }

  async function pushWithOptions() {
    const options: PushOptions = {
      follow_tags: pushFollowTags,
      atomic: pushAtomic,
    };
    await run("push", () => repoStore.push(undefined, undefined, false, undefined, undefined, options));
  }

  async function fetchWithOptions() {
    if (parsedFetchDeepen === "invalid") return;
    const options: FetchOptions = {
      prune: fetchPruneTags ? true : fetchPrune,
      tags: fetchTags,
      prune_tags: fetchPruneTags,
      deepen: fetchUnshallow ? null : parsedFetchDeepen,
      unshallow: fetchUnshallow && fetchDepthAvailable,
    };
    if (fetchPruneTags) {
      const confirmed = await confirmPruneTags();
      if (confirmed === null) return;
      options.confirmed_prune_tags = confirmed;
    }
    await run("fetch", () => repoStore.fetch(fetchRemote || undefined, undefined, options));
  }

  /**
   * The token of the tags the person agreed to delete, or null when the fetch
   * must wait: the list was just put on show, or could not be read.
   */
  async function confirmPruneTags(): Promise<string | null> {
    if (busy) return null;
    const path = repoPath;
    busy = "fetch";
    try {
      const step = await nextPruneTagsStep(fetchRemote, shownPruneTags, repoStore.pruneTagsPreview);
      if (repoPath !== path) return null;
      if (step.kind === "fetch") return step.confirmed;
      armed = { kind: "prune-tags", key: "fetch-prune-tags", preview: step.preview };
      return null;
    } catch (error) {
      toastStore.error(formatError(error));
      return null;
    } finally {
      busy = null;
    }
  }

  function setAutoFetch(enabled: boolean, minutes: number) {
    const path = repoPath;
    if (!path) return;
    try {
      repoStore.setAutoFetch(path, { enabled, minutes });
      const saved = repoStore.autoFetchSetting(path);
      autoFetchOn = saved?.enabled ?? false;
      autoFetchMinutes = saved?.minutes ?? minutes;
    } catch (error) {
      autoFetchOn = false;
      toastStore.error(formatError(error));
    }
  }

  async function load() {
    guard?.cancel();
    const active = createAsyncGuard();
    guard = active;
    void repoStore.pullRebaseConfig().then((value) => {
      if (active.isLive()) pullRebaseConfig = value;
    }).catch(() => {
      if (active.isLive()) pullRebaseConfig = null;
    });
    // Loaded independently: a broken .gitmodules must not hide the remotes.
    await Promise.all([
      (async () => {
        try {
          const list = await repoStore.listRemotes();
          if (!active.isLive()) return;
          remotes = list.remotes;
          if (fetchRemote && !list.remotes.some((r) => r.name === fetchRemote)) {
            fetchRemote = "";
          }
          remotesTruncated = list.truncated;
          remotesError = null;
        } catch (err) {
          if (!active.isLive()) return;
          remotes = [];
          remotesTruncated = false;
          remotesError = reportPanelError("remotes", err);
        } finally {
          if (active.isLive()) remotesLoaded = true;
        }
      })(),
      (async () => {
        try {
          const all = await repoStore.stashBackups();
          if (!active.isLive()) return;
          stashBackups = all;
          stashBackupsError = null;
        } catch (err) {
          if (!active.isLive()) return;
          stashBackupsError = reportPanelError("stash-backups", err);
        }
      })(),
      (async () => {
        try {
          const list = await repoStore.listSubmodules();
          if (!active.isLive()) return;
          submodules = sortSubmodules(list.submodules);
          submodulesTruncated = list.truncated;
          submodulesError = null;
        } catch (err) {
          if (!active.isLive()) return;
          submodules = [];
          submodulesTruncated = false;
          submodulesError = reportPanelError("submodules", err);
        } finally {
          if (active.isLive()) submodulesLoaded = true;
        }
      })(),
      (async () => {
        try {
          const entries = await repoStore.listRepoConfig();
          if (!active.isLive()) return;
          const nextName = effectiveConfigEntry(entries, "user.name")?.value ?? "";
          const nextEmail = effectiveConfigEntry(entries, "user.email")?.value ?? "";
          if (!configLoaded || identityNameDraft === identityNameSaved) {
            identityNameDraft = nextName;
          }
          if (!configLoaded || identityEmailDraft === identityEmailSaved) {
            identityEmailDraft = nextEmail;
          }
          identityNameSaved = nextName;
          identityEmailSaved = nextEmail;
          configEntries = entries;
          configError = null;
        } catch (err) {
          if (!active.isLive()) return;
          configEntries = [];
          configError = reportPanelError("config", err);
        } finally {
          if (active.isLive()) configLoaded = true;
        }
      })(),
      (async () => {
        try {
          const text = await repoStore.readGitExclude();
          if (!active.isLive()) return;
          if (!excludeLoaded || excludeDraft === excludeSaved) {
            excludeDraft = text;
          }
          excludeSaved = text;
          excludeError = null;
        } catch (err) {
          if (!active.isLive()) return;
          excludeError = reportPanelError("exclude", err);
        } finally {
          if (active.isLive()) excludeLoaded = true;
        }
      })(),
      (async () => {
        try {
          const status = await repoStore.sparseCheckoutStatus();
          if (!active.isLive()) return;
          sparseStatus = status;
          sparseError = null;
        } catch (err) {
          if (!active.isLive()) return;
          sparseStatus = { ...EMPTY_SPARSE_STATUS, paths: [] };
          sparseError = reportPanelError("sparse-checkout", err);
        } finally {
          if (active.isLive()) sparseLoaded = true;
        }
      })(),
      (async () => {
        try {
          const status = await repoStore.lfsStatus();
          if (!active.isLive()) return;
          lfsStatus = status;
          lfsError = null;
        } catch (err) {
          if (!active.isLive()) return;
          lfsStatus = null;
          lfsError = reportPanelError("lfs", err);
        } finally {
          if (active.isLive()) lfsLoaded = true;
        }
      })(),
    ]);
  }

  async function run(key: string, action: () => Promise<{ ok: boolean; error?: string; cause?: unknown; surfaced?: boolean }>) {
    if (busy) return;
    busy = key;
    try {
      const outcome = await action();
      // The store has already surfaced remote cancellations and secret-scan refusals.
      if (!outcome.ok && !outcome.surfaced && ipcErrorKind(outcome.cause) !== "remote_cancelled") {
        const message = outcome.error ?? "The action couldn't be completed.";
        toastStore.error(
          isStaleStackError(outcome.cause)
            ? "The stash list changed — refreshed. Try again."
            : message,
        );
      }
      await load();
    } catch (err) {
      toastStore.error(formatError(err));
    } finally {
      busy = null;
      armed = null;
      renamingRemote = null;
      renameTo = "";
      renameError = null;
    }
  }

  /** The list as it is on screen when the question is asked is what is cleared. */
  async function clearStashes() {
    const target = repoStore.captureTarget();
    const shown = stashEntries;
    if (!target) return;
    const agreed = await askConfirm({
      title: "Clear all stashes",
      message: clearQuestion(shown.length),
      confirmLabel: "Clear all",
    });
    if (!agreed) return;
    await run("stash-clear", async () => {
      const outcome = await repoStore.stashClear(shown, target);
      if (outcome.ok && outcome.output) toastStore.success(clearedNotice(outcome.output));
      return outcome;
    });
  }

  async function bringBack(backup: StashBackup) {
    await run(`stash-bring-back-${backup.reference}`, async () => {
      const outcome = await repoStore.stashBringBack(backup.reference);
      if (outcome.ok && outcome.output) toastStore.success(broughtBackNotice(outcome.output));
      return outcome;
    });
  }

  /** Stash actions arm first when they can lose work. */
  function activateStash(entry: StashEntry, action: StashAction) {
    const entryKey = stashEntryKey(entry);
    const key = `stash-${action}-${entryKey}`;
    if (isDestructiveStashAction(action) && armed?.key !== key) {
      armed = { kind: "stash", key, action, entryKey };
      return;
    }
    void run(key, () => repoStore.stashAction(action, entry, restoreIndex && action !== "drop" ? { restoreIndex } : {}));
  }

  function toggleStashBranch(entry: StashEntry) {
    const entryKey = stashEntryKey(entry);
    armed = null;
    branchingKey = branchingKey === entryKey ? null : entryKey;
    stashBranchName = "";
  }

  async function branchFromStash(entry: StashEntry) {
    const branchName = stashBranchName.trim();
    const entryKey = stashEntryKey(entry);
    if (!branchName) return;
    await run(`stash-branch-${entryKey}`, async () => {
      const outcome = await repoStore.stashAction("branch", entry, { branchName });
      if (outcome.ok && branchingKey === entryKey) branchingKey = null;
      return outcome;
    });
  }

  function remoteActionKey(change: RemoteChange): string {
    return change.kind === "seturl"
      ? `remote-seturl-${change.push ? "push" : "fetch"}-${change.name}`
      : `remote-${change.kind}-${change.name}`;
  }

  function resetEditRemote() {
    editingRemote = null;
    editUrl = "";
    editError = null;
    editPush = false;
    editDropCredentials = false;
  }

  function cancelEditRemote() {
    resetEditRemote();
    if (armed?.kind === "remote") armed = null;
  }

  function activateRemote(change: RemoteChange) {
    const key = remoteActionKey(change);
    if (isDestructiveRemoteChange(change) && armed?.key !== key) {
      armed = { kind: "remote", key, change };
      return;
    }
    const path = repoPath;
    void run(key, async () => {
      const outcome = await repoStore.remoteChange(change);
      if (outcome.ok && change.kind === "seturl" && repoPath === path) {
        resetEditRemote();
      }
      return outcome;
    });
  }

  function activateSubmodule(change: SubmoduleChange) {
    const ident = "path" in change ? (change.path ?? "all") : "all";
    const verb = change.kind === "update" && change.remote ? "remote" : change.kind;
    const key = `submodule-${verb}-${ident}`;
    if (isDestructiveSubmoduleChange(change) && armed?.key !== key) {
      armed = { kind: "submodule", key, change };
      return;
    }
    void run(key, () => repoStore.submoduleChange(change));
  }

  function submitAddSubmodule() {
    addSubError = submoduleAddProblem(addSubUrl, addSubPath);
    if (addSubError) return;
    const url = addSubUrl.trim();
    const path = addSubPath.trim();
    const branch = addSubBranch.trim() || null;
    void run("submodule-add", async () => {
      const outcome = await repoStore.submoduleChange({ kind: "add", url, path, branch });
      if (outcome.ok && addSubUrl.trim() === url) {
        addSubUrl = "";
        addSubPath = "";
        addSubBranch = "";
      }
      return outcome;
    });
  }

  function submitSubmoduleBranch(path: string) {
    const branch = editSubBranchValue.trim();
    if (!branch) {
      editSubBranchError = "Enter a branch name, '.' to track the superproject branch, or use Reset to default.";
      return;
    }
    editSubBranchError = null;
    void run(`submodule-setbranch-${path}`, async () => {
      const outcome = await repoStore.submoduleChange({ kind: "setbranch", path, branch });
      if (outcome.ok && editingSubBranch === path) {
        editingSubBranch = null;
        editSubBranchValue = "";
      }
      return outcome;
    });
  }

  function resetSubmoduleBranch(path: string) {
    editSubBranchError = null;
    void run(`submodule-setbranch-${path}`, async () => {
      const outcome = await repoStore.submoduleChange({ kind: "setbranch", path, branch: null });
      if (outcome.ok && editingSubBranch === path) {
        editingSubBranch = null;
        editSubBranchValue = "";
      }
      return outcome;
    });
  }

  function submitSubmoduleUrl(path: string) {
    const urlErr = validateRemoteUrl(editSubUrlValue);
    if (urlErr) {
      editSubUrlError = urlErr;
      return;
    }
    editSubUrlError = null;
    const url = editSubUrlValue.trim();
    const sync = editSubUrlSync;
    void run(`submodule-seturl-${path}`, async () => {
      const outcome = await repoStore.submoduleChange({ kind: "seturl", path, url, sync });
      if (outcome.ok && editingSubUrl === path) {
        editingSubUrl = null;
        editSubUrlValue = "";
      }
      return outcome;
    });
  }

  function submitAddRemote() {
    const nameErr = validateRemoteName(addName);
    const urlErr = validateRemoteUrl(addUrl);
    addError = nameErr ?? urlErr;
    if (addError) return;
    const name = addName.trim();
    const url = addUrl.trim();
    void run("remote-add", async () => {
      const outcome = await repoStore.remoteChange({ kind: "add", name, url });
      if (outcome.ok) {
        addName = "";
        addUrl = "";
        addError = null;
      }
      return outcome;
    });
  }

  function submitSetUrl(name: string) {
    const urlErr = validateRemoteUrl(editUrl);
    if (urlErr) {
      editError = urlErr;
      if (armed?.kind === "remote") armed = null;
      return;
    }
    editError = null;
    activateRemote({
      kind: "seturl",
      name,
      url: editUrl.trim(),
      push: editPush,
      drop_credentials: editDropCredentials,
    });
  }

  function submitRename(name: string) {
    const nameErr = validateRemoteName(renameTo);
    if (nameErr) {
      renameError = nameErr;
      return;
    }
    const newName = renameTo.trim();
    if (newName === name) {
      renameError = "The new name is the same as the current one.";
      return;
    }
    renameError = null;
    activateRemote({ kind: "rename", name, new_name: newName });
  }

  const initializable = $derived(initializableSubmodules(submodules));
  const syncable = $derived(submodules.filter(canSync));

  async function refreshPullRebaseConfig() {
    try {
      pullRebaseConfig = await repoStore.pullRebaseConfig();
    } catch {
      pullRebaseConfig = null;
    }
  }

  async function saveIdentity() {
    const err = identityProblem(identityNameDraft, identityEmailDraft);
    identityError = err;
    if (err) return;
    const name = identityNameDraft.trim();
    const email = identityEmailDraft.trim();
    await run("config-identity", async () => {
      const nameOutcome = await repoStore.setRepoConfig("user.name", name);
      if (!nameOutcome.ok) return nameOutcome;
      const emailOutcome = await repoStore.setRepoConfig("user.email", email);
      if (emailOutcome.ok) {
        identityNameSaved = name;
        identityEmailSaved = email;
        identityNameDraft = name;
        identityEmailDraft = email;
        identityError = null;
      }
      return emailOutcome;
    });
  }

  async function saveConfigKey(key: string, value: string) {
    if (!value) return;
    await run(`config-set-${key}`, async () => {
      const outcome = await repoStore.setRepoConfig(key, value);
      if (outcome.ok && key === "pull.rebase") {
        await refreshPullRebaseConfig();
      }
      return outcome;
    });
  }

  async function unsetConfigKey(key: string) {
    await run(`config-unset-${key}`, async () => {
      const outcome = await repoStore.unsetRepoConfig(key);
      if (outcome.ok && key === "pull.rebase") {
        await refreshPullRebaseConfig();
      }
      return outcome;
    });
  }

  async function saveGitExclude() {
    const next = excludeDraft;
    await run("git-exclude-save", async () => {
      const outcome = await repoStore.writeGitExclude(next);
      if (outcome.ok) {
        excludeSaved = next;
      }
      return outcome;
    });
  }

  async function submitSparseAdd() {
    const parsed = parseSparsePathInput(sparsePathInput);
    sparseInputError = parsed.error;
    if (parsed.error) return;
    if (sparseStatus.enabled && !sparseStatus.cone_mode) {
      if (armed?.kind !== "sparse-cone-switch") {
        armed = { kind: "sparse-cone-switch", key: "sparse-cone-switch", paths: parsed.paths };
        return;
      }
      await run("sparse-checkout-set", async () => {
        const outcome = await repoStore.sparseCheckoutSet(parsed.paths);
        if (outcome.ok) {
          sparsePathInput = "";
          sparseInputError = null;
        }
        return outcome;
      });
      return;
    }
    const actionKey = sparseStatus.enabled ? "sparse-checkout-add" : "sparse-checkout-set";
    await run(actionKey, async () => {
      const outcome = sparseStatus.enabled
        ? await repoStore.sparseCheckoutAdd(parsed.paths)
        : await repoStore.sparseCheckoutSet(parsed.paths);
      if (outcome.ok) {
        sparsePathInput = "";
        sparseInputError = null;
      }
      return outcome;
    });
  }

  async function removeSparseDirectory(dir: string) {
    const remaining = sparseStatus.paths.filter((item) => item !== dir);
    await run(`sparse-remove-${dir}`, () => repoStore.sparseCheckoutSet(remaining));
  }

  function activateSparseDisable() {
    if (armed?.kind !== "sparse-disable") {
      armed = { kind: "sparse-disable", key: "sparse-disable" };
      return;
    }
    void run("sparse-checkout-disable", () => repoStore.sparseCheckoutDisable());
  }

  function revertGitExclude() {
    excludeDraft = excludeSaved;
  }

  async function submitLfsTrack() {
    const err = validateLfsPattern(lfsTrackPattern);
    lfsTrackError = err;
    if (err) return;
    const pattern = lfsTrackPattern.trim();
    const lockable = lfsTrackLockable;
    await run("lfs-track", async () => {
      const outcome = await repoStore.lfsTrack(pattern, lockable);
      if (outcome.ok && lfsTrackPattern.trim() === pattern) {
        lfsTrackPattern = "";
        lfsTrackLockable = false;
        lfsTrackError = null;
      }
      return outcome;
    });
  }

  function activateLfsUntrack(pattern: string) {
    const key = `lfs-untrack-${pattern}`;
    if (armed?.kind !== "lfs-untrack" || armed.key !== key) {
      armed = { kind: "lfs-untrack", key, pattern };
      return;
    }
    void run(key, () => repoStore.lfsUntrack(pattern));
  }

  async function loadLfsLocks() {
    if (lfsLocksLoading) return;
    lfsLocksGuard?.cancel();
    const active = createAsyncGuard();
    lfsLocksGuard = active;
    lfsLocksLoading = true;
    lfsLocksError = null;
    try {
      const report = await repoStore.lfsListLocks();
      if (!active.isLive()) return;
      lfsLocks = report;
      lfsLocksLoaded = true;
    } catch (err) {
      if (!active.isLive()) return;
      lfsLocksError = reportPanelError("lfs-locks", err);
    } finally {
      if (active.isLive()) lfsLocksLoading = false;
    }
  }

  async function submitLfsLock() {
    const err = validateLfsPath(lfsLockPath);
    lfsLockError = err;
    if (err) return;
    const filePath = lfsLockPath.trim();
    await run("lfs-lock", async () => {
      const outcome = await repoStore.lfsLock(filePath);
      if (outcome.ok && lfsLockPath.trim() === filePath) {
        lfsLockPath = "";
        lfsLockError = null;
      }
      return outcome;
    });
    if (lfsLocksLoaded) {
      void loadLfsLocks();
    }
  }

  async function lockTrackedFile(filePath: string) {
    await run(`lfs-lock-${filePath}`, () => repoStore.lfsLock(filePath));
    if (lfsLocksLoaded) {
      void loadLfsLocks();
    }
  }

  async function unlockLfsLock(id: string, path: string) {
    await run(`lfs-unlock-${id}`, () => repoStore.lfsUnlock({ id, path, force: false }));
    if (lfsLocksLoaded) {
      void loadLfsLocks();
    }
  }

  function activateLfsForceUnlock(id: string, path: string) {
    const key = `lfs-force-unlock-${id}`;
    if (armed?.kind !== "lfs-force-unlock" || armed.key !== key) {
      armed = { kind: "lfs-force-unlock", key, id, path };
      return;
    }
    void run(key, async () => {
      const outcome = await repoStore.lfsUnlock({ id, path, force: true });
      if (outcome.ok && lfsLocksLoaded) {
        void loadLfsLocks();
      }
      return outcome;
    });
  }
</script>

<!-- `embedded` drops the pane chrome so this can be a section inside the Work
     view without nesting a second scroll container inside the first, which
     traps the wheel and strands the reader mid-page. -->
<div
  class={embedded
    ? "text-xs font-sans"
    : "gp-page bg-background text-xs font-sans"}
>
  <div class={embedded ? "space-y-4" : "gp-page-body"}>
    <!-- Remotes -->
    <section class="gp-card rounded-2xl p-4">
      <header class="mb-3 flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <Cloud size={15} class="shrink-0 text-accent" />
          <h2 class="font-semibold text-textPrimary">Remotes</h2>
          <span class="truncate text-meta {remotesError ? 'text-danger' : 'text-textMuted'}">
            {remotesError ? "Couldn't read remotes" : remotesLoaded ? describeRemotes(remotes) : null}{#if !remotesError && !remotesLoaded}<div class="w-28"><Skeleton variant="text" height="0.625rem" /></div>{/if}
          </span>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          onclick={() => void load()}
          disabled={busy !== null}
          title="Refresh remotes and submodules"
          aria-label="Refresh remotes and submodules"
        >
          <RefreshCw size={11} />
        </button>
      </header>

      <div class="mb-3 flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-edge p-2.5 text-meta text-textMuted">
        <label class="inline-flex items-center gap-1.5">
          Fetch
          <select class="gp-select" data-size="sm" bind:value={fetchRemote} aria-label="Fetch remote" disabled={busy !== null || remotes.length === 0}>
            <option value="">All remotes</option>
            {#each remotes as r (r.name)}
              <option value={r.name}>{r.name}</option>
            {/each}
          </select>
        </label>
        <span title={fetchPruneTags ? "Prune tags requires --prune, so prune stays enabled." : "Remove remote-tracking references that no longer exist on the remote (--prune)."}>
          <Checkbox
            label="Prune"
            checked={fetchPrune || fetchPruneTags}
            disabled={busy !== null || fetchPruneTags}
            onchange={(next) => (fetchPrune = next)}
          />
        </span>
        <Checkbox
          label="Tags"
          checked={fetchTags}
          disabled={busy !== null}
          onchange={(next) => (fetchTags = next)}
        />
        <span title={fetchRemote === "" ? "Choose one remote to prune tags. With all remotes, each one would delete the tags only another one has." : "Remove local tags absent from the remote (--prune-tags; enables --prune). You see them before anything is deleted."}>
          <Checkbox
            label="Prune tags"
            checked={fetchPruneTags}
            disabled={busy !== null || fetchRemote === ""}
            onchange={(next) => {
              pruneTagsTicked = next;
              if (armed?.kind === "prune-tags") armed = null;
              if (next) fetchPrune = true;
            }}
          />
        </span>
        <label class="inline-flex items-center gap-1" title={fetchDepthAvailable ? "Deepen a shallow repository by N commits (--deepen)." : "Choose one remote to deepen its history."}>
          Deepen
          <input
            type="text"
            inputmode="numeric"
            placeholder="—"
            class="gp-field w-16 font-mono text-meta!"
            aria-label="Deepen commit count"
            aria-invalid={fetchDeepenInvalid ? "true" : undefined}
            bind:value={fetchDeepen}
            disabled={busy !== null || !fetchDepthAvailable || fetchUnshallow}
          />
        </label>
        <span title={fetchDepthAvailable ? "Convert a shallow repository into a full clone (--unshallow)." : "Choose one remote to fetch its full history."}>
          <Checkbox
            label="Unshallow"
            checked={fetchUnshallow && fetchDepthAvailable}
            disabled={busy !== null || !fetchDepthAvailable}
            onchange={(next) => {
              fetchUnshallow = next;
              if (next) fetchDeepen = "";
            }}
          />
        </span>
        <span class="flex-1"></span>
        {#if fetchDeepenInvalid}
          <span role="alert" class="text-danger">1–{MAX_FETCH_DEEPEN.toLocaleString()}</span>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={shownPruneTags ? "danger" : undefined}
          disabled={busy !== null || remotes.length === 0 || fetchDeepenInvalid}
          onclick={() => void fetchWithOptions()}
        >
          {#if busy === "fetch"}<Loader2 size={11} class="animate-spin" />{:else}<Download size={11} />{/if}
          {shownPruneTags ? "Confirm fetch and delete tags" : "Fetch"}
        </button>
        {#if shownPruneTags}
          <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
            Cancel
          </button>
          <p role="alert" class="w-full break-words leading-relaxed text-danger">
            {pruneTagsConsequence(shownPruneTags)}
          </p>
        {/if}
      </div>

      <div class="mb-3 flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-edge p-2.5 text-meta text-textMuted">
        <label class="inline-flex items-center gap-1.5">
          Pull by
          <select class="gp-select" data-size="sm" bind:value={pullStrategy} disabled={busy !== null}>
            <option value="config">{pullRebaseConfig ? `pull.rebase (${pullRebaseConfig})` : "git's default (merge)"}</option>
            <option value="merge">Merging (--no-rebase)</option>
            <option value="rebase">Rebasing local commits (--rebase)</option>
          </select>
        </label>
        <button type="button" class="gp-btn" data-size="sm" disabled={busy !== null || !$repoStore.currentBranch} onclick={() => void pull()}>
          {#if busy === "pull"}<Loader2 size={11} class="animate-spin" />{:else}<Download size={11} />{/if} Pull
        </button>
        <span class="flex-1"></span>
        <span title="Off by default. Fetches this repository in the background; background tabs are fetched less often, and nothing runs while the window is hidden or the app is busy.">
          <Checkbox label="Auto-fetch every" checked={autoFetchOn} onchange={(next) => setAutoFetch(next, autoFetchMinutes)} />
        </span>
        <select class="gp-select" data-size="sm" value={autoFetchMinutes} disabled={!autoFetchOn} aria-label="Auto-fetch interval"
          onchange={(event) => setAutoFetch(true, Number(event.currentTarget.value))}>
          {#each [5, 10, 15, 30, 60, 120, 240].filter((m) => m >= MIN_AUTO_FETCH_MINUTES && m <= MAX_AUTO_FETCH_MINUTES) as minutes (minutes)}
            <option value={minutes}>{minutes} min</option>
          {/each}
        </select>
      </div>

      <div class="mb-3 flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-edge p-2.5 text-meta text-textMuted">
        <span>Push</span>
        <span title="Push annotated tags reachable from the pushed commits (--follow-tags).">
          <Checkbox
            label="Follow tags"
            checked={pushFollowTags}
            disabled={busy !== null}
            onchange={(next) => (pushFollowTags = next)}
          />
        </span>
        <span title="Require the remote to update all refs or none (--atomic). Fails cleanly if the remote does not support atomic pushes.">
          <Checkbox
            label="Atomic"
            checked={pushAtomic}
            disabled={busy !== null}
            onchange={(next) => (pushAtomic = next)}
          />
        </span>
        <span class="flex-1"></span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy !== null || !$repoStore.currentBranch || remotes.length === 0}
          onclick={() => void pushWithOptions()}
        >
          {#if busy === "push"}<Loader2 size={11} class="animate-spin" />{:else}<Upload size={11} />{/if} Push
        </button>
      </div>

      {#if remotesTruncated}
        <p class="mb-2 flex items-start gap-1.5 text-meta text-warn">
          <AlertTriangle size={11} class="mt-0.5 shrink-0" />
          <span>Showing {remotes.length} remotes. More exist in .git/config and are not listed.</span>
        </p>
      {/if}
      {#if remotesError}
        <p role="alert" class="text-meta text-danger">{remotesError}</p>
      {:else if remotes.length === 0}
        {#if remotesLoaded}
          <EmptyState icon={Cloud} title="Nothing to fetch from or push to" hint="Add a remote to sync this repository." compact />
        {:else}
          <Skeleton variant="rect" height="8rem" />
        {/if}
      {:else}
        <ul class="space-y-2">
          {#each remotes as remote (remote.name)}
            {@const pruneKey = `remote-prune-${remote.name}`}
            {@const removeKey = `remote-remove-${remote.name}`}
            {@const setKey = `remote-seturl-${editPush ? "push" : "fetch"}-${remote.name}`}
            {@const clearPushKey = `remote-clearpushurl-${remote.name}`}
            <li class="rounded-xl border border-edgeSoft px-3 py-2">
              <div class="flex flex-wrap items-center gap-2">
                <span class="font-mono font-semibold text-textPrimary">{remote.name}</span>
                {#if remote.is_default}
                  <span class="gp-chip" data-tone="accent">default</span>
                {/if}
                <span class="text-meta text-textMuted">
                  {remote.tracking_branches} tracked branch{remote.tracking_branches === 1 ? "" : "es"}
                </span>
              </div>
              <p class="mt-1 truncate font-mono text-meta text-textMuted">
                {remote.fetch_url ?? "no fetch URL"}
                {#if remoteHost(remote.fetch_url)}
                  <span class="text-faint"> · {remoteHost(remote.fetch_url)}</span>
                {/if}
              </p>
              {#if hasSplitUrls(remote)}
                <!-- Either a deliberate fork workflow or work going to the
                     wrong repository; both are invisible if collapsed. -->
                <div class="mt-1.5 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-meta text-warn">
                  <div class="flex min-w-0 items-start gap-1.5">
                    <AlertTriangle size={11} class="mt-0.5 shrink-0" />
                    <span class="min-w-0 break-all">
                      Pushes go elsewhere: <span class="font-mono">{remote.push_url}</span>
                    </span>
                  </div>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    data-variant={armed?.key === clearPushKey ? "danger" : undefined}
                    disabled={busy !== null}
                    onclick={() => activateRemote({ kind: "clearpushurl", name: remote.name })}
                  >
                    {armed?.key === clearPushKey ? "Confirm clear push URL" : "Clear push URL"}
                  </button>
                </div>
              {/if}
              {#if remote.has_credentials}
                <p class="mt-1 flex items-start gap-1.5 text-meta text-warn">
                  <ShieldAlert size={11} class="mt-0.5 shrink-0" />
                  <span>This URL embeds a password or token. It is hidden here and kept when you apply the URL shown, but it is stored in plain text in .git/config.</span>
                </p>
              {/if}
              <div class="mt-2 flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  class="gp-btn" data-size="sm"
                  disabled={busy !== null}
                  onclick={() => {
                    editingRemote = remote.name;
                    editPush = false;
                    editUrl = remote.fetch_url ?? "";
                    editError = null;
                    editDropCredentials = false;
                    renamingRemote = null;
                    renameError = null;
                    armed = null;
                  }}
                >
                  Set URL
                </button>
                <button
                  type="button"
                  class="gp-btn" data-size="sm"
                  disabled={busy !== null}
                  onclick={() => {
                    renamingRemote = remote.name;
                    renameTo = remote.name;
                    renameError = null;
                    resetEditRemote();
                    armed = null;
                  }}
                >
                  Rename
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant={armed?.key === pruneKey ? "danger" : undefined}
                  disabled={busy !== null}
                  onclick={() => activateRemote({ kind: "prune", name: remote.name })}
                >
                  {armed?.key === pruneKey ? "Confirm prune" : "Prune"}
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant={armed?.key === removeKey ? "danger" : undefined}
                  disabled={busy !== null}
                  onclick={() => activateRemote({ kind: "remove", name: remote.name })}
                >
                  <Trash2 size={11} />
                  {armed?.key === removeKey ? "Confirm remove" : "Remove"}
                </button>
                {#if armed?.kind === "remote" && armed.change.name === remote.name}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
                    Cancel
                  </button>
                {/if}
              </div>
              {#if editingRemote === remote.name}
                <!-- Justified: Escape bubbles from any control inside the Set URL form to dismiss it. -->
                <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
                <form
                  class="mt-2 flex flex-wrap items-center gap-1.5"
                  onsubmit={(e) => {
                    e.preventDefault();
                    submitSetUrl(remote.name);
                  }}
                  onkeydown={(e) => {
                    if (e.key === "Escape" && busy === null) {
                      e.preventDefault();
                      cancelEditRemote();
                    }
                  }}
                >
                  <div class="w-full">
                    <div class="gp-segmented" role="group" aria-label="URL target for {remote.name}">
                      <button
                        type="button"
                        class="gp-seg-btn"
                        aria-pressed={!editPush}
                        data-active={!editPush ? "true" : "false"}
                        disabled={busy !== null}
                        onclick={() => {
                          editPush = false;
                          editUrl = remote.fetch_url ?? "";
                          editError = null;
                          editDropCredentials = false;
                          armed = null;
                        }}
                      >
                        Fetch URL
                      </button>
                      <button
                        type="button"
                        class="gp-seg-btn"
                        aria-pressed={editPush}
                        data-active={editPush ? "true" : "false"}
                        disabled={busy !== null}
                        onclick={() => {
                          editPush = true;
                          editUrl = remote.push_url ?? remote.fetch_url ?? "";
                          editError = null;
                          editDropCredentials = false;
                          armed = null;
                        }}
                      >
                        Push URL
                      </button>
                    </div>
                  </div>
                  <input
                    class="gp-field min-w-0 flex-1 font-mono text-meta!"
                    bind:value={editUrl}
                    aria-label="{editPush ? 'New push URL' : 'New fetch URL'} for {remote.name}"
                    placeholder="https://github.com/owner/repo.git"
                  />
                  {#if remote.has_credentials}
                    <div class="w-full">
                      <Checkbox
                        label="Remove the saved password or token (otherwise it is kept)"
                        checked={editDropCredentials}
                        onchange={(next) => (editDropCredentials = next)}
                      />
                    </div>
                  {/if}
                  <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy !== null}>
                    {armed?.key === setKey ? "Confirm URL" : "Apply URL"}
                  </button>
                  <button type="button" class="gp-btn" data-size="sm" disabled={busy !== null} onclick={cancelEditRemote}>
                    Cancel
                  </button>
                  {#if editPush && remote.push_url}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant={armed?.key === clearPushKey ? "danger" : undefined}
                      disabled={busy !== null}
                      onclick={() => activateRemote({ kind: "clearpushurl", name: remote.name })}
                    >
                      {armed?.key === clearPushKey ? "Confirm clear push URL" : "Clear push URL"}
                    </button>
                  {/if}
                </form>
                {#if editError}
                  <p role="alert" class="mt-1 text-meta text-danger">{editError}</p>
                {/if}
              {/if}
              {#if renamingRemote === remote.name}
                <form
                  class="mt-2 flex flex-wrap items-center gap-1.5"
                  onsubmit={(e) => {
                    e.preventDefault();
                    submitRename(remote.name);
                  }}
                >
                  <input
                    class="gp-field min-w-0 flex-1 font-mono text-meta!"
                    bind:value={renameTo}
                    aria-label="New name for {remote.name}"
                    placeholder="upstream"
                  />
                  <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy !== null}>
                    Apply name
                  </button>
                </form>
                {#if renameError}
                  <p role="alert" class="mt-1 text-meta text-danger">{renameError}</p>
                {:else if renameTo.trim() && renameTo.trim() !== remote.name}
                  <p class="mt-1 text-meta leading-relaxed text-textMuted">
                    {remoteChangeConsequence({ kind: "rename", name: remote.name, new_name: renameTo.trim() })}
                  </p>
                {/if}
              {/if}
              {#if armed?.kind === "remote" && armed.change.name === remote.name}
                <p class="mt-1.5 text-meta leading-relaxed text-danger">
                  {remoteChangeConsequence(armed.change)}
                </p>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}

      <form
        class="mt-3 flex flex-col gap-1.5"
        onsubmit={(e) => {
          e.preventDefault();
          submitAddRemote();
        }}
      >
        <div class="flex flex-wrap items-center gap-1.5">
          <input
            class="gp-field w-28 font-mono text-meta!"
            bind:value={addName}
            aria-label="Remote name"
            placeholder="origin"
          />
          <input
            class="gp-field min-w-0 flex-1 font-mono text-meta!"
            bind:value={addUrl}
            aria-label="Remote URL"
            placeholder="https://github.com/owner/repo.git"
          />
          <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy !== null}>
            {#if busy === "remote-add"}<Loader2 size={11} class="animate-spin" />{/if}
            <Plus size={11} />
            Add remote
          </button>
        </div>
        {#if addError}
          <p role="alert" class="text-meta text-danger">{addError}</p>
        {/if}
      </form>
    </section>

    <!-- Submodules -->
    <section class="gp-card rounded-2xl p-4">
      <header class="mb-3 flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <Package size={15} class="shrink-0 text-accent" />
          <h2 class="font-semibold text-textPrimary">Submodules</h2>
          <span class="truncate text-meta {submodulesError ? 'text-danger' : 'text-textMuted'}">
            {submodulesError ? "Couldn't read submodules" : submodulesLoaded ? describeSubmodules(submodules) : null}{#if !submodulesError && !submodulesLoaded}<div class="w-28"><Skeleton variant="text" height="0.625rem" /></div>{/if}
          </span>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          {#if syncable.length > 0}
            <button
              type="button"
              class="gp-btn" data-size="sm"
              disabled={busy !== null}
              onclick={() =>
                activateSubmodule({ kind: "sync", path: null, recursive: true })}
            >
              {#if busy === "submodule-sync-all"}<Loader2 size={11} class="animate-spin" />{/if}
              <span>Sync URLs</span>
            </button>
          {/if}
          {#if initializable.length > 0}
            <button
              type="button"
              class="gp-btn" data-variant="primary" data-size="sm"
              disabled={busy !== null}
              onclick={() =>
                activateSubmodule({ kind: "update", path: null, recursive: true })}
            >
              {#if busy === "submodule-update-all"}<Loader2 size={11} class="animate-spin" />{/if}
              <span>Initialize {initializable.length}</span>
            </button>
          {/if}
        </div>
      </header>

      {#if submodulesTruncated}
        <p class="mb-2 flex items-start gap-1.5 text-meta text-warn">
          <AlertTriangle size={11} class="mt-0.5 shrink-0" />
          <span>Showing {submodules.length} submodules. More exist and are not listed.</span>
        </p>
      {/if}
      {#if submodulesError}
        <p role="alert" class="text-meta text-danger">{submodulesError}</p>
      {:else if submodules.length === 0}
        {#if submodulesLoaded}
          <p class="text-meta text-textMuted">Nothing is embedded in this repository.</p>
        {:else}
          <Skeleton variant="text" width="40%" height="0.875rem" />
        {/if}
      {:else}
        <ul class="space-y-2">
          {#each submodules as sub (sub.path)}
            <li class="rounded-xl border border-edgeSoft px-3 py-2">
              <div class="flex flex-wrap items-center gap-2">
                <span class="font-mono text-textPrimary">{sub.path}</span>
                <span class="gp-chip" data-tone={needsAttention(sub) ? "warn" : "ok"}>
                  {submoduleStateLabel(sub.state)}
                </span>
                {#if sub.branch}
                  <span class="gp-chip font-mono" title="Tracked branch in .gitmodules">
                    {sub.branch}
                  </span>
                {/if}
                {#if sub.orphaned}
                  <span class="gp-chip" data-tone="danger">
                    not in .gitmodules
                  </span>
                {/if}
              </div>
              {#if sub.url}
                <p class="mt-0.5 break-all font-mono text-meta text-textMuted">{sub.url}</p>
              {/if}
              {#if needsAttention(sub)}
                <p class="mt-1 text-meta leading-relaxed text-textMuted">
                  {submoduleStateExplanation(sub.state)}
                </p>
              {/if}
              {#if blockedInitializeReason(sub)}
                <!-- Saying why the button is absent is the only way the user
                     learns the real problem is a missing .gitmodules entry. -->
                <p class="mt-1 text-meta leading-relaxed text-danger">
                  {blockedInitializeReason(sub)}
                </p>
              {:else if canInitialize(sub)}
                <button
                  type="button"
                  class="gp-btn mt-1.5" data-size="sm"
                  disabled={busy !== null}
                  onclick={() =>
                    activateSubmodule({ kind: "update", path: sub.path, recursive: true })}
                >
                  Initialize
                </button>
              {/if}
              <div class="mt-1.5 flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy !== null || sub.orphaned}
                  onclick={() => {
                    editingSubBranch = editingSubBranch === sub.path ? null : sub.path;
                    editSubBranchValue = sub.branch ?? "";
                    editSubBranchError = null;
                    editingSubUrl = null;
                    editSubUrlError = null;
                    armed = null;
                  }}
                >
                  Set branch
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy !== null || sub.orphaned}
                  onclick={() => {
                    editingSubUrl = editingSubUrl === sub.path ? null : sub.path;
                    editSubUrlValue = sub.url ?? "";
                    editSubUrlSync = true;
                    editSubUrlError = null;
                    editingSubBranch = null;
                    editSubBranchError = null;
                    armed = null;
                  }}
                >
                  Set URL
                </button>
                {#if canSync(sub)}
                  <button
                    type="button"
                    class="gp-btn" data-size="sm"
                    disabled={busy !== null}
                    onclick={() =>
                      activateSubmodule({ kind: "sync", path: sub.path, recursive: false })}
                  >
                    Sync URL
                  </button>
                {/if}
                {#if canUpdateFromRemote(sub)}
                  {@const remoteKey = `submodule-remote-${sub.path}`}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant={armed?.key === remoteKey ? "danger" : undefined}
                    disabled={busy !== null}
                    onclick={() =>
                      activateSubmodule({ kind: "update", path: sub.path, recursive: false, remote: true })}
                  >
                    {#if busy === remoteKey}<Loader2 size={11} class="animate-spin" />{/if}
                    {armed?.key === remoteKey ? "Confirm update" : "Update from remote"}
                  </button>
                {/if}
                {#if canDeinit(sub)}
                  {@const deinitKey = `submodule-deinit-${sub.path}`}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant={armed?.key === deinitKey ? "danger" : undefined}
                    disabled={busy !== null}
                    onclick={() =>
                      activateSubmodule({ kind: "deinit", path: sub.path, force: false })}
                  >
                    {armed?.key === deinitKey ? "Confirm deinit" : "Remove working copy"}
                  </button>
                {/if}
                {#if armed?.kind === "submodule" && armed.change.path === sub.path}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
                    Cancel
                  </button>
                {/if}
              </div>
              {#if editingSubBranch === sub.path}
                <form
                  class="mt-2 flex flex-wrap items-center gap-1.5"
                  onsubmit={(e) => {
                    e.preventDefault();
                    submitSubmoduleBranch(sub.path);
                  }}
                >
                  <input
                    class="gp-field min-w-0 flex-1 font-mono text-meta!"
                    bind:value={editSubBranchValue}
                    aria-label="Tracked branch for {sub.path}"
                    placeholder="main (or . for superproject branch)"
                  />
                  <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy !== null}>
                    {#if busy === `submodule-setbranch-${sub.path}`}<Loader2 size={11} class="animate-spin" />{/if}
                    Apply branch
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy !== null}
                    onclick={() => resetSubmoduleBranch(sub.path)}
                  >
                    Reset to default
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy !== null}
                    onclick={() => {
                      editingSubBranch = null;
                      editSubBranchError = null;
                    }}
                  >
                    Cancel
                  </button>
                </form>
                {#if editSubBranchError}
                  <p role="alert" class="mt-1 text-meta text-danger">{editSubBranchError}</p>
                {/if}
              {/if}
              {#if editingSubUrl === sub.path}
                <form
                  class="mt-2 flex flex-wrap items-center gap-1.5"
                  onsubmit={(e) => {
                    e.preventDefault();
                    submitSubmoduleUrl(sub.path);
                  }}
                >
                  <input
                    class="gp-field min-w-0 flex-1 font-mono text-meta!"
                    bind:value={editSubUrlValue}
                    aria-label="Remote URL for {sub.path}"
                    placeholder="https://github.com/owner/repo.git"
                  />
                  <div class="w-full">
                    <Checkbox
                      label="Sync submodule URL recursively"
                      checked={editSubUrlSync}
                      disabled={busy !== null}
                      onchange={(next) => (editSubUrlSync = next)}
                    />
                  </div>
                  <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy !== null}>
                    {#if busy === `submodule-seturl-${sub.path}`}<Loader2 size={11} class="animate-spin" />{/if}
                    Apply URL
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy !== null}
                    onclick={() => {
                      editingSubUrl = null;
                      editSubUrlError = null;
                    }}
                  >
                    Cancel
                  </button>
                </form>
                {#if editSubUrlError}
                  <p role="alert" class="mt-1 text-meta text-danger">{editSubUrlError}</p>
                {/if}
              {/if}
              {#if armed?.kind === "submodule" && armed.change.path === sub.path}
                <p class="mt-1.5 text-meta leading-relaxed text-danger">
                  {submoduleChangeConsequence(armed.change)}
                </p>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}

      <form
        class="mt-3 flex flex-col gap-1.5"
        onsubmit={(e) => {
          e.preventDefault();
          submitAddSubmodule();
        }}
      >
        <div class="flex flex-wrap items-center gap-1.5">
          <input
            class="gp-field min-w-40 flex-1 font-mono text-meta!"
            bind:value={addSubUrl}
            aria-label="Submodule URL"
            placeholder="https://github.com/owner/repo.git"
          />
          <input
            class="gp-field w-28 font-mono text-meta!"
            bind:value={addSubPath}
            aria-label="Submodule folder"
            placeholder="vendor/lib"
          />
          <input
            class="gp-field w-28 font-mono text-meta!"
            bind:value={addSubBranch}
            aria-label="Submodule branch, optional"
            placeholder="Branch (optional)"
          />
          <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy !== null || $repoStore.isBare}>
            {#if busy === "submodule-add"}<Loader2 size={11} class="animate-spin" />{/if}
            <Plus size={11} />
            Add submodule
          </button>
        </div>
        {#if addSubError}
          <p role="alert" class="text-meta text-danger">{addSubError}</p>
        {:else if addSubUrl.trim() && addSubPath.trim()}
          <p class="text-meta leading-relaxed text-textMuted">
            {submoduleChangeConsequence({ kind: "add", url: addSubUrl.trim(), path: addSubPath.trim(), branch: null })}
          </p>
        {/if}
      </form>
    </section>

    <!-- Git LFS -->
    <section class="gp-card rounded-2xl p-4">
      <header class="mb-3 flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <HardDrive size={15} class="shrink-0 text-accent" />
          <h2 class="font-semibold text-textPrimary">Git LFS</h2>
          <span class="truncate text-meta {lfsError ? 'text-danger' : 'text-textMuted'}">
            {lfsError ? "Couldn't read Git LFS" : lfsLoaded && lfsStatus ? describeLfsStatus(lfsStatus) : null}{#if !lfsError && !lfsLoaded}<div class="w-28"><Skeleton variant="text" height="0.625rem" /></div>{/if}
          </span>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          onclick={() => void load()}
          disabled={busy !== null}
          title="Refresh Git LFS status"
          aria-label="Refresh Git LFS status"
        >
          <RefreshCw size={11} />
        </button>
      </header>

      {#if lfsError}
        <p role="alert" class="text-meta text-danger">{lfsError}</p>
      {:else if !lfsLoaded}
        <Skeleton variant="rect" height="6rem" />
      {:else if lfsStatus && !lfsStatus.installed}
        <div class="rounded-xl border border-edgeSoft px-3 py-2.5 text-meta text-textMuted">
          <p class="font-medium text-textPrimary">Git LFS is not installed on this machine.</p>
          <p class="mt-0.5 leading-relaxed">
            Install <code class="font-mono">git-lfs</code> and run <code class="font-mono">git lfs install</code> to track large files or manage remote file locks here.
          </p>
        </div>
      {:else if lfsStatus}
        {#if lfsStatus.version}
          <p class="mb-3 font-mono text-meta text-textMuted">{lfsStatus.version}</p>
        {/if}

        <!-- Tracking patterns -->
        <div class="space-y-2">
          <h3 class="font-medium text-textPrimary">Tracking patterns</h3>
          {#if lfsStatus.rules.length === 0}
            <p class="text-meta text-textMuted">No Git LFS patterns are tracked yet.</p>
          {:else}
            <ul class="space-y-1.5">
              {#each lfsStatus.rules as rule (rule.pattern + "::" + rule.source)}
                {@const untrackKey = `lfs-untrack-${rule.pattern}`}
                <li class="rounded-xl border border-edgeSoft px-3 py-2">
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <div class="flex min-w-0 flex-wrap items-center gap-2">
                      <span class="font-mono font-medium text-textPrimary">{rule.pattern}</span>
                      <span class="font-mono text-meta text-textMuted">{rule.source}</span>
                      {#if rule.lockable}
                        <span class="gp-chip" data-tone="accent">lockable</span>
                      {/if}
                    </div>
                    <div class="flex items-center gap-1.5">
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-variant={armed?.kind === "lfs-untrack" && armed.key === untrackKey ? "danger" : undefined}
                        disabled={busy !== null}
                        onclick={() => activateLfsUntrack(rule.pattern)}
                      >
                        {#if busy === untrackKey}<Loader2 size={11} class="animate-spin" />{/if}
                        {armed?.kind === "lfs-untrack" && armed.key === untrackKey ? "Confirm untrack" : "Untrack"}
                      </button>
                      {#if armed?.kind === "lfs-untrack" && armed.key === untrackKey}
                        <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
                          Cancel
                        </button>
                      {/if}
                    </div>
                  </div>
                  {#if armed?.kind === "lfs-untrack" && armed.key === untrackKey}
                    <p class="mt-1.5 text-meta leading-relaxed text-danger">
                      {lfsUntrackConsequence(rule.pattern)}
                    </p>
                  {/if}
                </li>
              {/each}
            </ul>
          {/if}

          <form
            class="flex flex-col gap-1.5"
            onsubmit={(e) => {
              e.preventDefault();
              void submitLfsTrack();
            }}
          >
            <div class="flex flex-wrap items-center gap-2">
              <input
                class="gp-field min-w-40 flex-1 font-mono text-meta!"
                bind:value={lfsTrackPattern}
                aria-label="Git LFS track pattern"
                placeholder="*.psd or assets/*.bin"
                disabled={busy !== null}
              />
              <Checkbox
                label="Lockable"
                checked={lfsTrackLockable}
                disabled={busy !== null}
                onchange={(next) => (lfsTrackLockable = next)}
              />
              <button
                type="submit"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy !== null || $repoStore.isBare}
              >
                {#if busy === "lfs-track"}<Loader2 size={11} class="animate-spin" />{:else}<Plus size={11} />{/if}
                Track pattern
              </button>
            </div>
            {#if lfsTrackError}
              <p role="alert" class="text-meta text-danger">{lfsTrackError}</p>
            {/if}
          </form>
        </div>

        <!-- Tracked files -->
        <div class="mt-4 space-y-2">
          <div class="flex items-center justify-between gap-2">
            <h3 class="font-medium text-textPrimary">Tracked files</h3>
            <span class="text-meta text-textMuted">
              {lfsStatus.total_files} file{lfsStatus.total_files === 1 ? "" : "s"}
            </span>
          </div>
          {#if lfsStatus.files_truncated}
            <p class="flex items-start gap-1.5 text-meta text-warn">
              <AlertTriangle size={11} class="mt-0.5 shrink-0" />
              <span>Showing {lfsStatus.files.length} of {lfsStatus.total_files} tracked files. More exist and are not listed.</span>
            </p>
          {/if}
          {#if lfsStatus.files.length === 0}
            <p class="text-meta text-textMuted">No files are currently stored in Git LFS.</p>
          {:else}
            <ul class="max-h-56 space-y-1.5 overflow-y-auto">
              {#each lfsStatus.files as file (file.path)}
                <li class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-edgeSoft px-3 py-1.5">
                  <div class="flex min-w-0 flex-wrap items-center gap-2">
                    <span class="truncate font-mono text-textPrimary">{file.path}</span>
                    <span class="gp-chip" data-tone={file.downloaded ? "ok" : "warn"}>
                      {file.downloaded ? "downloaded" : "pointer"}
                    </span>
                    {#if file.size}
                      <span class="font-mono text-meta text-textMuted">{file.size}</span>
                    {/if}
                  </div>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={busy !== null}
                    onclick={() => void lockTrackedFile(file.path)}
                  >
                    {#if busy === `lfs-lock-${file.path}`}<Loader2 size={11} class="animate-spin" />{:else}<Lock size={11} />{/if}
                    Lock
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </div>

        <!-- File locks (on-demand) -->
        <div class="mt-4 space-y-2">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <h3 class="font-medium text-textPrimary">File locks</h3>
              {#if lfsLocksLoaded && lfsLocks}
                <span class="text-meta text-textMuted">
                  {lfsLocks.total} lock{lfsLocks.total === 1 ? "" : "s"}
                </span>
              {/if}
            </div>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy !== null || lfsLocksLoading}
              onclick={() => void loadLfsLocks()}
            >
              {#if lfsLocksLoading}<Loader2 size={11} class="animate-spin" />{:else}<RefreshCw size={11} />{/if}
              {lfsLocksLoaded ? "Refresh locks" : "Load locks"}
            </button>
          </div>

          {#if lfsLocksError}
            <p role="alert" class="text-meta text-danger">{lfsLocksError}</p>
          {:else if !lfsLocksLoaded}
            <p class="text-meta text-textMuted">
              Remote locks load on demand so offline repositories stay responsive.
            </p>
          {:else if lfsLocks}
            {#if lfsLocks.truncated}
              <p class="flex items-start gap-1.5 text-meta text-warn">
                <AlertTriangle size={11} class="mt-0.5 shrink-0" />
                <span>Showing {lfsLocks.locks.length} of {lfsLocks.total} locks. More exist on the remote and are not listed.</span>
              </p>
            {/if}
            {#if lfsLocks.locks.length === 0}
              <p class="text-meta text-textMuted">No active remote locks.</p>
            {:else}
              <ul class="space-y-1.5">
                {#each lfsLocks.locks as lock (lock.id)}
                  {@const forceKey = `lfs-force-unlock-${lock.id}`}
                  <li class="rounded-xl border border-edgeSoft px-3 py-2">
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <div class="min-w-0">
                        <p class="truncate font-mono font-medium text-textPrimary">{lock.path}</p>
                        <p class="mt-0.5 text-meta text-textMuted">
                          ID <span class="font-mono">{lock.id}</span>{#if lock.owner} · {lock.owner}{/if}{#if lock.locked_at} · {lock.locked_at}{/if}
                        </p>
                      </div>
                      <div class="flex flex-wrap items-center gap-1.5">
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={busy !== null}
                          onclick={() => void unlockLfsLock(lock.id, lock.path)}
                        >
                          {#if busy === `lfs-unlock-${lock.id}`}<Loader2 size={11} class="animate-spin" />{:else}<LockOpen size={11} />{/if}
                          Unlock
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          data-variant={armed?.kind === "lfs-force-unlock" && armed.key === forceKey ? "danger" : undefined}
                          disabled={busy !== null}
                          onclick={() => activateLfsForceUnlock(lock.id, lock.path)}
                        >
                          {#if busy === forceKey}<Loader2 size={11} class="animate-spin" />{/if}
                          {armed?.kind === "lfs-force-unlock" && armed.key === forceKey ? "Confirm force unlock" : "Force unlock"}
                        </button>
                        {#if armed?.kind === "lfs-force-unlock" && armed.key === forceKey}
                          <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
                            Cancel
                          </button>
                        {/if}
                      </div>
                    </div>
                    {#if armed?.kind === "lfs-force-unlock" && armed.key === forceKey}
                      <p class="mt-1.5 text-meta leading-relaxed text-danger">
                        {lfsForceUnlockConsequence(lock.path)}
                      </p>
                    {/if}
                  </li>
                {/each}
              </ul>
            {/if}
          {/if}

          <form
            class="flex flex-col gap-1.5"
            onsubmit={(e) => {
              e.preventDefault();
              void submitLfsLock();
            }}
          >
            <div class="flex flex-wrap items-center gap-1.5">
              <input
                class="gp-field min-w-40 flex-1 font-mono text-meta!"
                bind:value={lfsLockPath}
                aria-label="File path to lock"
                placeholder="assets/hero.psd"
                disabled={busy !== null}
              />
              <button
                type="submit"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy !== null}
              >
                {#if busy === "lfs-lock"}<Loader2 size={11} class="animate-spin" />{:else}<Lock size={11} />{/if}
                Lock file
              </button>
            </div>
            {#if lfsLockError}
              <p role="alert" class="text-meta text-danger">{lfsLockError}</p>
            {/if}
          </form>
        </div>
      {/if}
    </section>

    <!-- Stash -->
    <section class="gp-card rounded-2xl p-4">
      <header class="mb-3 flex items-center gap-2">
        <Archive size={15} class="shrink-0 text-accent" />
        <h2 class="font-semibold text-textPrimary">Stash</h2>
        <span class="text-meta text-textMuted">
          {stashEntries.length} entr{stashEntries.length === 1 ? "y" : "ies"}
        </span>
        {#if stashEntries.length > 0 && !stashFailed}
          <button
            type="button"
            class="gp-btn ml-auto"
            data-size="sm"
            disabled={busy !== null || $repoStore.stashTruncated}
            title={$repoStore.stashTruncated ? "The whole list has to be readable before it can be cleared" : "Save all stashes in a backup, then clear the list"}
            onclick={() => void clearStashes()}
          >
            {#if busy === "stash-clear"}<Loader2 size={11} class="animate-spin" />{/if}
            <span>Clear all…</span>
          </button>
        {/if}
      </header>

      <form class="mb-3 space-y-2" onsubmit={(event) => { event.preventDefault(); void saveStash(); }}>
        <label class="block text-meta text-textMuted">
          Stash message
          <input class="gp-field mt-1 w-full" bind:value={stashMessage} maxlength={4096} placeholder="What are you setting aside?" disabled={busy !== null} />
        </label>
        <div class="flex flex-wrap gap-3 text-meta text-textMuted">
          <Checkbox label="Include untracked files" checked={includeUntracked && !stagedOnly} disabled={busy !== null || stagedOnly} onchange={(next) => (includeUntracked = next)} />
          <Checkbox label="Keep staged changes" checked={keepIndex && !stagedOnly} disabled={busy !== null || stagedOnly} onchange={(next) => (keepIndex = next)} />
          <Checkbox label="Only selected files" checked={stashSelectedOnly && !stagedOnly} disabled={busy !== null || stagedOnly || changedPaths.length === 0} onchange={(next) => (stashSelectedOnly = next)} />
          <Checkbox label="Only staged changes" checked={stagedOnly} disabled={busy !== null} onchange={(next) => (stagedOnly = next)} />
        </div>
        {#if stashSelectedOnly && !stagedOnly}
          {#if changedPaths.length > STASH_PICKER_LIMIT}
            <p class="text-meta text-warn">{changedPaths.length} changed files is too many to pick from here. Stash the whole working tree instead.</p>
          {:else}
            <fieldset class="max-h-40 overflow-y-auto rounded-lg border border-edge p-2 space-y-0.5" disabled={busy !== null} aria-label="Files to stash">
              {#each changedPaths as path (path)}
                <label class="flex items-center gap-1.5 text-meta font-mono">
                  <Checkbox
                    ariaLabel={path}
                    checked={stashPaths.includes(path)}
                    onchange={(next) => (stashPaths = next ? [...stashPaths, path] : stashPaths.filter((p) => p !== path))}
                  />
                  <span class="truncate">{path}</span>
                </label>
              {/each}
            </fieldset>
            <p class="text-meta text-textMuted">{stashPaths.length} of {changedPaths.length} selected</p>
          {/if}
        {/if}
        <p class="text-meta text-textMuted">
          {#if stagedOnly}
            Unstaged and untracked changes stay. Apply or Pop brings the stashed changes back unstaged; new files stay staged. "Restore staged state" brings them back staged.
          {:else}
            {keepIndex ? "Staged changes remain ready to commit. " : ""}Ignored files stay in the working tree.
          {/if}
        </p>
        <button type="submit" class="gp-btn" disabled={busy !== null || !$repoStore.statuses.length || $repoStore.isBare}>Save stash</button>
      </form>
      {#if $repoStore.stashTruncated}
        <p class="mb-2 text-meta text-warn">Showing {stashEntries.length} entries from a limited stash list. Older or incomplete entries are not shown.</p>
      {/if}
      {#if stashFailed}
        <!-- An unreadable stack must not render as an empty one: a forgotten
             stash is work that exists nowhere else. -->
        <p class="flex items-start gap-1.5 text-meta text-warn">
          <AlertTriangle size={11} class="mt-0.5 shrink-0" />
          <span>The stash list couldn't be read, so this may not be complete.</span>
        </p>
      {:else if stashEntries.length === 0}
        <EmptyState icon={Archive} title="No stashed changes" compact />
      {:else}
        <div class="mb-2 text-meta text-textMuted">
          <Checkbox label="Restore staged state (--index)" checked={restoreIndex} disabled={busy !== null} onchange={(next) => (restoreIndex = next)} />
        </div>
        <ul class="space-y-2">
          {#each stashEntries as entry (stashEntryKey(entry))}
            <li class="rounded-xl border border-edgeSoft px-3 py-2">
              <p class="truncate font-medium text-textPrimary">{stashTitle(entry)}</p>
              <p class="mt-0.5 font-mono text-meta text-textMuted">{stashSubtitle(entry)}</p>
              <div class="mt-2 flex flex-wrap items-center gap-1.5">
                <button type="button" class="gp-btn" data-size="sm" aria-expanded={previewKey === stashEntryKey(entry)} onclick={() => void previewStash(entry)}>{previewKey === stashEntryKey(entry) ? "Close preview" : "Preview"}</button>
                <button type="button" class="gp-btn" data-size="sm" title="Opens this stash in History's Diff, with every file listed" onclick={() => void repoStore.selectStashDiff(entry.oid)}>Open in Diff</button>
                {#each STASH_ACTIONS as action (action)}
                  {@const key = `stash-${action}-${stashEntryKey(entry)}`}
                  {@const isArmed = armed?.kind === "stash" && armed.key === key}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant={isArmed ? "danger" : action === "apply" ? "primary" : undefined}
                    disabled={busy !== null}
                    title={stashActionConsequence(action)}
                    onclick={() =>
                      // The entry travels whole, so its object id can never be
                      // separated from its index.
                      activateStash(entry, action)}
                  >
                    {#if busy === key}<Loader2 size={11} class="animate-spin" />{/if}
                    <span>{isArmed ? `Confirm: ${stashActionLabel(action)}` : stashActionLabel(action)}</span>
                  </button>
                {/each}
                <button type="button" class="gp-btn" data-size="sm" disabled={busy !== null} aria-expanded={branchingKey === stashEntryKey(entry)} title={stashActionConsequence("branch")} onclick={() => toggleStashBranch(entry)}>{stashActionLabel("branch")}</button>
                {#if armed?.kind === "stash" && armed.entryKey === stashEntryKey(entry)}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
                    Cancel
                  </button>
                {/if}
              </div>
              {#if armed?.kind === "stash" && armed.entryKey === stashEntryKey(entry)}
                <p class="mt-1.5 text-meta leading-relaxed text-danger">
                  {stashActionConsequence(armed.action)}
                </p>
              {/if}
              {#if branchingKey === stashEntryKey(entry)}
                <form class="mt-2 space-y-1.5" onsubmit={(event) => { event.preventDefault(); void branchFromStash(entry); }}>
                  <p class="text-meta leading-relaxed text-textMuted">{stashActionConsequence("branch")}</p>
                  <div class="flex flex-wrap items-center gap-1.5">
                    <input class="gp-field min-w-40 flex-1" bind:value={stashBranchName} maxlength={256} placeholder="New branch name" aria-label="New branch name" disabled={busy !== null} />
                    <button type="submit" class="gp-btn" data-size="sm" data-variant="primary" disabled={busy !== null || !stashBranchName.trim()}>
                      {#if busy === `stash-branch-${stashEntryKey(entry)}`}<Loader2 size={11} class="animate-spin" />{/if}
                      <span>Create</span>
                    </button>
                    <button type="button" class="gp-btn" data-size="sm" disabled={busy !== null} onclick={() => toggleStashBranch(entry)}>Cancel</button>
                  </div>
                </form>
              {/if}
              {#if previewKey === stashEntryKey(entry)}
                <div class="mt-3" aria-label="Stash preview">
                  {#if previewError}<p role="alert" class="text-meta text-danger">{previewError}</p>
                  {:else if preview}
                    {#if preview.truncated}<p class="mb-2 text-meta text-warn">Preview is incomplete. {preview.truncation_reason ?? "The diff exceeds the display limit."} Open in Diff lists every file, and reads each on its own.</p>{/if}
                    <div class="h-80 overflow-hidden rounded-lg border border-edgeSoft"><LazyView load={loadCodeViewer} name="Stash preview" props={{ filePath: `stash-${entry.index}.diff`, content: preview.text, readOnly: true }} /></div>
                  {:else}<Skeleton variant="rect" height="20rem" />{/if}
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if stashBackupsError}
        <p role="status" class="mt-3 text-meta text-warn">Backups of cleared stashes couldn't be read: {stashBackupsError}</p>
      {/if}
      {#if stashBackups.backups.length > 0}
        <h4 class="mt-4 text-textPrimary">Backups of the stash list</h4>
        <p class="mt-0.5 text-meta leading-relaxed text-textMuted">{BACKUPS_STAY}</p>
      {/if}
      {#each stashBackups.backups as backup (backup.reference)}
        <div class="mt-3 rounded-xl border border-edgeSoft px-3 py-2">
          <p class="text-textPrimary">{backupTitle(backup)}</p>
          <code class="mt-0.5 block select-all break-all font-mono text-meta text-textMuted">{removalLine(backup)}</code>
          {#if backup.problem !== null}
            <p role="status" class="mt-1 text-meta text-warn">{backup.problem}</p>
          {:else if backup.missing > 0}
            <button type="button" class="gp-btn mt-2" data-size="sm" disabled={busy !== null || stashFailed} onclick={() => void bringBack(backup)}>
              {#if busy === `stash-bring-back-${backup.reference}`}<Loader2 size={11} class="animate-spin" />{/if}
              <span>Bring back {backup.missing}</span>
            </button>
          {/if}
        </div>
      {/each}
      {#if stashBackups.truncated}
        <p class="mt-2 text-meta text-textMuted">There are older backups. This line lists all of them:</p>
        <code class="block select-all break-all font-mono text-meta text-textMuted">git for-each-ref {STASH_BACKUPS}</code>
      {/if}
    </section>

    <!-- Repository Config -->
    <section class="gp-card rounded-2xl p-4">
      <header class="mb-3 flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <SlidersHorizontal size={15} class="shrink-0 text-accent" />
          <h2 class="font-semibold text-textPrimary">Repository Config</h2>
          <span class="truncate text-meta {configError ? 'text-danger' : 'text-textMuted'}">
            {configError ? "Couldn't read config" : configLoaded ? describeRepoConfig(configEntries) : null}{#if !configError && !configLoaded}<div class="w-28"><Skeleton variant="text" height="0.625rem" /></div>{/if}
          </span>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          onclick={() => void load()}
          disabled={busy !== null}
          title="Refresh repository config"
          aria-label="Refresh repository config"
        >
          <RefreshCw size={11} />
        </button>
      </header>

      {#if configError}
        <p role="alert" class="text-meta text-danger">{configError}</p>
      {:else if !configLoaded}
        <Skeleton variant="rect" height="8rem" />
      {:else}
        {@const nameEffective = effectiveConfigEntry(configEntries, "user.name")}
        {@const nameLocal = localConfigEntry(configEntries, "user.name")}
        {@const emailEffective = effectiveConfigEntry(configEntries, "user.email")}
        {@const emailLocal = localConfigEntry(configEntries, "user.email")}

        <!-- Proactive local Git identity -->
        <form
          class="mb-4 rounded-xl border border-edgeSoft p-3 space-y-2.5"
          onsubmit={(event) => { event.preventDefault(); void saveIdentity(); }}
        >
          <div class="flex items-center justify-between gap-2">
            <div>
              <h3 class="font-medium text-textPrimary">Local Identity</h3>
              <p class="text-meta text-textMuted">Override commit author name and email for this repository.</p>
            </div>
            <button
              type="submit"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              disabled={busy !== null}
            >
              {#if busy === "config-identity"}<Loader2 size={11} class="animate-spin" />{/if}
              Save identity
            </button>
          </div>
          <div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
            <div class="space-y-1">
              <div class="flex items-center justify-between gap-2 text-meta">
                <label class="font-mono text-textMuted" for="repo-config-user-name">user.name</label>
                <div class="flex items-center gap-1.5">
                  <span class="rounded-md border border-edgeSoft px-1.5 py-0.5 text-micro text-textMuted">
                    {scopeBadgeLabel(nameEffective?.scope ?? null)}
                  </span>
                  {#if nameLocal}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy !== null}
                      title="Remove local user.name override"
                      onclick={() => void unsetConfigKey("user.name")}
                    >
                      <RotateCcw size={10} /> Reset to inherited
                    </button>
                  {/if}
                </div>
              </div>
              <input
                id="repo-config-user-name"
                class="gp-field w-full"
                bind:value={identityNameDraft}
                placeholder="Your Name"
                maxlength={256}
                disabled={busy !== null}
              />
            </div>
            <div class="space-y-1">
              <div class="flex items-center justify-between gap-2 text-meta">
                <label class="font-mono text-textMuted" for="repo-config-user-email">user.email</label>
                <div class="flex items-center gap-1.5">
                  <span class="rounded-md border border-edgeSoft px-1.5 py-0.5 text-micro text-textMuted">
                    {scopeBadgeLabel(emailEffective?.scope ?? null)}
                  </span>
                  {#if emailLocal}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy !== null}
                      title="Remove local user.email override"
                      onclick={() => void unsetConfigKey("user.email")}
                    >
                      <RotateCcw size={10} /> Reset to inherited
                    </button>
                  {/if}
                </div>
              </div>
              <input
                id="repo-config-user-email"
                class="gp-field w-full"
                bind:value={identityEmailDraft}
                placeholder="you@example.org"
                maxlength={320}
                disabled={busy !== null}
              />
            </div>
          </div>
          {#if identityError}
            <p role="alert" class="text-meta text-danger">{identityError}</p>
          {/if}
        </form>

        <!-- Curated local Git settings -->
        <ul class="space-y-2">
          {#each CURATED_SELECT_SETTINGS as setting (setting.key)}
            {@const effective = effectiveConfigEntry(configEntries, setting.key)}
            {@const local = localConfigEntry(configEntries, setting.key)}
            {@const currentValue = effective?.value ?? ""}
            <li class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-edgeSoft px-3 py-2">
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-2">
                  <span class="font-mono font-medium text-textPrimary">{setting.label}</span>
                  <span class="rounded-md border border-edgeSoft px-1.5 py-0.5 text-micro text-textMuted">
                    {scopeBadgeLabel(effective?.scope ?? null)}
                  </span>
                </div>
                <p class="mt-0.5 text-meta text-textMuted">{setting.description}</p>
              </div>
              <div class="flex items-center gap-1.5">
                <select
                  class="gp-select"
                  data-size="sm"
                  aria-label={setting.key}
                  value={currentValue}
                  disabled={busy !== null}
                  onchange={(event) => void saveConfigKey(setting.key, event.currentTarget.value)}
                >
                  {#if !setting.options.some((opt) => opt.value === currentValue)}
                    <option value={currentValue}>
                      {currentValue ? `${currentValue} (custom)` : "Inherited (unset)"}
                    </option>
                  {/if}
                  {#each setting.options as opt (opt.value)}
                    <option value={opt.value}>{opt.label}</option>
                  {/each}
                </select>
                {#if local}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy !== null}
                    title={`Remove local ${setting.key} override`}
                    onclick={() => void unsetConfigKey(setting.key)}
                  >
                    {#if busy === `config-unset-${setting.key}`}<Loader2 size={10} class="animate-spin" />{:else}<RotateCcw size={10} />{/if}
                    Reset to inherited
                  </button>
                {/if}
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </section>

    <!-- Local Exclude -->
    <section class="gp-card rounded-2xl p-4">
      <header class="mb-3 flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <EyeOff size={15} class="shrink-0 text-accent" />
          <h2 class="font-semibold text-textPrimary">Local Exclude</h2>
          <span class="truncate text-meta {excludeError ? 'text-danger' : 'text-textMuted'}">
            {excludeError ? "Couldn't read exclude" : excludeLoaded ? describeGitExclude(excludeSaved) : null}{#if !excludeError && !excludeLoaded}<div class="w-28"><Skeleton variant="text" height="0.625rem" /></div>{/if}
          </span>
        </div>
        {#if excludeDirty}
          <span class="text-meta text-warn">Unsaved changes</span>
        {/if}
      </header>

      <p class="mb-2 text-meta text-textMuted">
        Patterns in <code class="font-mono">.git/info/exclude</code> stay local to this repository and its linked worktrees without modifying <code class="font-mono">.gitignore</code>.
      </p>

      {#if excludeError}
        <p role="alert" class="text-meta text-danger">{excludeError}</p>
      {:else if !excludeLoaded}
        <Skeleton variant="rect" height="6rem" />
      {:else}
        <textarea
          class="gp-field-multi w-full font-mono text-xs leading-relaxed"
          rows={6}
          bind:value={excludeDraft}
          disabled={busy !== null}
          aria-label="Local exclude patterns"
          placeholder={"# Patterns ignored only in this clone\n.env.local\n*.tmp"}
        ></textarea>
        <div class="mt-2 flex items-center gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            disabled={busy !== null || !excludeDirty}
            onclick={() => void saveGitExclude()}
          >
            {#if busy === "git-exclude-save"}<Loader2 size={11} class="animate-spin" />{/if}
            Save
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy !== null || !excludeDirty}
            onclick={revertGitExclude}
          >
            Revert
          </button>
        </div>
      {/if}
    </section>

    <!-- Sparse Checkout -->
    <section class="gp-card rounded-2xl p-4" data-testid="sparse-checkout-section">
      <header class="mb-3 flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <FolderTree size={15} class="shrink-0 text-accent" />
          <h2 class="font-semibold text-textPrimary">Sparse Checkout</h2>
          <span class="truncate text-meta {sparseError ? 'text-danger' : 'text-textMuted'}">
            {sparseError ? "Couldn't read sparse checkout" : sparseLoaded ? describeSparseCheckout(sparseStatus) : null}{#if !sparseError && !sparseLoaded}<div class="w-28"><Skeleton variant="text" height="0.625rem" /></div>{/if}
          </span>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          onclick={() => void load()}
          disabled={busy !== null}
          title="Refresh sparse checkout status"
          aria-label="Refresh sparse checkout status"
        >
          <RefreshCw size={11} />
        </button>
      </header>

      {#if sparseError}
        <p role="alert" class="text-meta text-danger">{sparseError}</p>
      {:else if !sparseLoaded}
        <Skeleton variant="rect" height="5rem" />
      {:else}
        {#if sparseStatus.enabled && !sparseStatus.cone_mode}
          <div class="gp-notice mb-3" data-tone="warn" role="status">
            <AlertTriangle size={14} class="shrink-0 mt-0.5 text-warn" />
            <div class="min-w-0 flex-1 space-y-1 text-meta">
              <p class="font-medium text-textPrimary">Non-cone pattern rules active (read-only)</p>
              <p class="text-textMuted">{sparseSwitchToConeConsequence(sparseStatus)}</p>
            </div>
          </div>
          {#if sparseStatus.paths.length > 0}
            <ul class="mb-3 space-y-1">
              {#each sparseStatus.paths as pattern (pattern)}
                <li class="rounded-lg border border-edgeSoft px-2.5 py-1.5 font-mono text-xs text-textPrimary">
                  {pattern}
                </li>
              {/each}
            </ul>
          {/if}
        {:else if sparseStatus.enabled}
          {#if sparseStatus.paths.length === 0}
            <p class="mb-3 text-meta text-textMuted">
              Only top-level files are checked out. Add folders below to materialize directories in this worktree.
            </p>
          {:else}
            <ul class="mb-3 space-y-1.5">
              {#each sparseStatus.paths as dir (dir)}
                <li class="flex items-center justify-between gap-2 rounded-xl border border-edgeSoft px-3 py-1.5">
                  <span class="min-w-0 truncate font-mono text-xs text-textPrimary" title={dir}>{dir}</span>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={busy !== null}
                    title={`Remove ${dir} from sparse checkout`}
                    onclick={() => void removeSparseDirectory(dir)}
                  >
                    {#if busy === `sparse-remove-${dir}`}<Loader2 size={10} class="animate-spin" />{:else}<Trash2 size={10} />{/if}
                    Remove
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        {:else}
          <p class="mb-3 text-meta text-textMuted">
            Full checkout is active. Enable cone mode to keep only selected directories on disk in large monorepos.
          </p>
        {/if}

        <form
          class="flex flex-wrap items-center gap-2"
          onsubmit={(event) => { event.preventDefault(); void submitSparseAdd(); }}
        >
          <input
            class="gp-field min-w-0 flex-1 font-mono text-xs"
            bind:value={sparsePathInput}
            placeholder="apps/web, packages/ui"
            aria-label="Sparse checkout folder paths"
            disabled={busy !== null}
            oninput={() => {
              sparseInputError = null;
              if (armed?.kind === "sparse-cone-switch") armed = null;
            }}
          />
          <button
            type="submit"
            class="gp-btn"
            data-size="sm"
            data-variant={armed?.kind === "sparse-cone-switch" ? "danger" : "primary"}
            disabled={busy !== null || !sparsePathInput.trim()}
          >
            {#if busy === "sparse-checkout-add" || busy === "sparse-checkout-set"}
              <Loader2 size={11} class="animate-spin" />
            {:else}
              <Plus size={11} />
            {/if}
            {#if sparseStatus.enabled && !sparseStatus.cone_mode}
              {armed?.kind === "sparse-cone-switch" ? "Confirm switch to cone mode" : "Switch to cone mode"}
            {:else if sparseStatus.enabled}
              Add folder
            {:else}
              Enable cone mode
            {/if}
          </button>
          {#if sparseStatus.enabled}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant={armed?.kind === "sparse-disable" ? "danger" : undefined}
              disabled={busy !== null}
              onclick={activateSparseDisable}
            >
              {#if busy === "sparse-checkout-disable"}<Loader2 size={11} class="animate-spin" />{/if}
              {armed?.kind === "sparse-disable" ? "Confirm disable" : "Disable sparse checkout"}
            </button>
          {/if}
        </form>

        {#if sparseInputError}
          <p role="alert" class="mt-2 text-meta text-danger">{sparseInputError}</p>
        {/if}

        {#if armed?.kind === "sparse-disable"}
          <div class="gp-notice mt-2" data-tone="warn" role="status">
            <AlertTriangle size={14} class="shrink-0 mt-0.5 text-warn" />
            <p class="min-w-0 flex-1 text-meta text-textMuted">{sparseDisableConsequence(sparseStatus)}</p>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => { armed = null; }}>
              Cancel
            </button>
          </div>
        {:else if armed?.kind === "sparse-cone-switch"}
          <div class="gp-notice mt-2" data-tone="warn" role="status">
            <AlertTriangle size={14} class="shrink-0 mt-0.5 text-warn" />
            <p class="min-w-0 flex-1 text-meta text-textMuted">
              {sparseSwitchToConeConsequence(sparseStatus)} Click again to replace them with {armed.paths.join(", ")}.
            </p>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => { armed = null; }}>
              Cancel
            </button>
          </div>
        {/if}
      {/if}
    </section>
  </div>
</div>
