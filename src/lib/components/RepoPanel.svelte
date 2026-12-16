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
  import {
    Cloud,
    Package,
    Archive,
    RefreshCw,
    AlertTriangle,
    ShieldAlert,
    Loader2,
    Plus,
    Trash2,
    Download,
    Upload,
    HardDrive,
    Lock,
    Unlock,
  } from "@lucide/svelte";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import {
    describeLfsSummary,
    formatLfsSize,
    loadLfsStatus,
    runLfsAction,
    shortOid,
    type LfsAction,
    type LfsLock,
    type LfsStatus,
    type LfsTransferProgressEvent,
  } from "../repos/lfs";
  import { DEFAULT_AUTO_FETCH_MINUTES, MAX_AUTO_FETCH_MINUTES, MIN_AUTO_FETCH_MINUTES } from "../repos/autoFetch";
  import {
    describeRemotes,
    hasSplitUrls,
    isDestructiveRemoteChange,
    remoteChangeConsequence,
    remoteHost,
    validateRemoteName,
    validateRemoteUrl,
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
    isDestructiveSubmoduleChange,
    needsAttention,
    sortSubmodules,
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

  let remotes = $state<RemoteInfo[]>([]);
  let remotesError = $state<string | null>(null);
  let remotesLoaded = $state(false);
  let remotesTruncated = $state(false);

  let submodules = $state<SubmoduleInfo[]>([]);
  let submodulesError = $state<string | null>(null);
  let submodulesLoaded = $state(false);
  let submodulesTruncated = $state(false);

  let lfsStatus = $state<LfsStatus | null>(null);
  let lfsError = $state<string | null>(null);
  let lfsLoaded = $state(false);
  let lfsTrackPattern = $state("");
  let lfsLockPath = $state("");
  let lfsLocks = $state<LfsLock[]>([]);
  let lfsLocksLoaded = $state(false);
  let lfsProgress = $state<LfsTransferProgressEvent | null>(null);
  let activeLfsProgressId: string | null = null;

  let busy = $state<string | null>(null);
  let stashMessage = $state("");
  let includeUntracked = $state(true);
  let keepIndex = $state(false);
  /** Stash only the ticked paths instead of the whole working tree. */
  let stashSelectedOnly = $state(false);
  let stashPaths = $state<string[]>([]);
  /** Selection lists past this are not rendered; stash the whole tree instead. */
  const STASH_PICKER_LIMIT = 500;
  type PullStrategy = "config" | "merge" | "rebase";
  let pullStrategy = $state<PullStrategy>("config");
  let pullRebaseConfig = $state<string | null>(null);
  let autoFetchOn = $state(false);
  let autoFetchMinutes = $state(DEFAULT_AUTO_FETCH_MINUTES);
  const changedPaths = $derived([...new Set($repoStore.statuses.map((status) => status.path))]);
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
    | { kind: "submodule"; key: string; change: SubmoduleChange };
  let armed = $state<Armed | null>(null);

  let addName = $state("");
  let addUrl = $state("");
  let addError = $state<string | null>(null);
  let editingRemote = $state<string | null>(null);
  let editUrl = $state("");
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
    stashMessage = "";
    includeUntracked = true;
    keepIndex = false;
    stashSelectedOnly = false;
    stashPaths = [];
    pullStrategy = "config";
    pullRebaseConfig = null;
    lfsStatus = null;
    lfsError = null;
    lfsLoaded = false;
    lfsTrackPattern = "";
    lfsLockPath = "";
    lfsLocks = [];
    lfsLocksLoaded = false;
    lfsProgress = null;
    activeLfsProgressId = null;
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
      renamingRemote = null;
      editingRemote = null;
      return;
    }
    void load();
  }

  $effect(() => () => { guard?.cancel(); previewGuard?.cancel(); });

  $effect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | null = null;
    void listen<LfsTransferProgressEvent>("lfs-transfer-progress", (event) => {
      if (disposed) return;
      const payload = event.payload;
      if (!activeLfsProgressId || payload.id !== activeLfsProgressId) return;
      lfsProgress = payload;
      if (payload.done) {
        activeLfsProgressId = null;
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    }).catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  });

  async function executeLfs(key: string, action: LfsAction, trackProgress = false) {
    const path = repoPath;
    if (!path || busy) return;
    busy = key;
    let progressId: string | undefined;
    if (trackProgress) {
      progressId = `lfs-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      activeLfsProgressId = progressId;
      lfsProgress = null;
    }
    try {
      const guarded = await runLfsAction(path, action, progressId);
      if (repoPath !== path) return;
      if (action.kind === "list_locks") {
        lfsLocks = guarded.output.locks;
        lfsLocksLoaded = true;
      } else if (action.kind === "lock" && guarded.output.lock) {
        lfsLocks = [...lfsLocks.filter((l) => l.id !== guarded.output.lock?.id), guarded.output.lock];
        lfsLocksLoaded = true;
        lfsLockPath = "";
      } else if (action.kind === "unlock" && guarded.output.lock) {
        lfsLocks = lfsLocks.filter((l) => l.id !== guarded.output.lock?.id);
      } else if (action.kind === "track") {
        lfsTrackPattern = "";
      }
      toastStore.info(guarded.output.summary);
      await load();
    } catch (err) {
      if (repoPath === path) {
        toastStore.error(formatError(err));
      }
    } finally {
      if (busy === key) busy = null;
      if (progressId && activeLfsProgressId === progressId) {
        activeLfsProgressId = null;
      }
    }
  }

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
      const paths = stashSelectedOnly ? stashPaths.filter((p) => changedPaths.includes(p)) : [];
      if (stashSelectedOnly && paths.length === 0) {
        return { ok: false, error: "Tick at least one file to stash, or stash the whole working tree." };
      }
      const outcome = await repoStore.stashSave(message.trim() || undefined, {
        include_untracked: includeUntracked, keep_index: keepIndex, paths,
      });
      if (outcome.ok && repoPath === path && stashMessage === message) stashMessage = "";
      if (outcome.ok && repoPath === path) stashPaths = [];
      return outcome;
    });
  }

  async function pull() {
    const rebase = pullStrategy === "config" ? undefined : pullStrategy === "rebase";
    await run("pull", () => repoStore.pull(undefined, undefined, rebase));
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
        const path = repoPath;
        if (!path) return;
        try {
          const status = await loadLfsStatus(path);
          if (!active.isLive()) return;
          lfsStatus = status;
          lfsError = null;
        } catch (err) {
          if (!active.isLive()) return;
          lfsStatus = null;
          lfsError = formatError(err);
        } finally {
          if (active.isLive()) lfsLoaded = true;
        }
      })(),
    ]);
  }

  async function run(key: string, action: () => Promise<{ ok: boolean; error?: string; cause?: unknown }>) {
    if (busy) return;
    busy = key;
    try {
      const outcome = await action();
      if (!outcome.ok) {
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

  /** Stash actions arm first when they can lose work. */
  function activateStash(entry: StashEntry, action: StashAction) {
    const entryKey = stashEntryKey(entry);
    const key = `stash-${action}-${entryKey}`;
    if (isDestructiveStashAction(action) && armed?.key !== key) {
      armed = { kind: "stash", key, action, entryKey };
      return;
    }
    void run(key, () => repoStore.stashAction(action, entry));
  }

  function activateRemote(change: RemoteChange) {
    const key = `remote-${change.kind}-${change.name}`;
    if (isDestructiveRemoteChange(change) && armed?.key !== key) {
      armed = { kind: "remote", key, change };
      return;
    }
    void run(key, () => repoStore.remoteChange(change));
  }

  function activateSubmodule(change: SubmoduleChange) {
    const ident = "path" in change ? (change.path ?? "all") : "all";
    const key = `submodule-${change.kind}-${ident}`;
    if (isDestructiveSubmoduleChange(change) && armed?.key !== key) {
      armed = { kind: "submodule", key, change };
      return;
    }
    void run(key, () => repoStore.submoduleChange(change));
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
      addError = urlErr;
      return;
    }
    activateRemote({ kind: "seturl", name, url: editUrl.trim(), push: false, drop_credentials: editDropCredentials });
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

      <div class="mb-3 flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-edge p-2.5 text-meta text-textSecondary">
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

      {#if remotesTruncated}
        <p class="mb-2 flex items-start gap-1.5 text-meta text-warn">
          <AlertTriangle size={11} class="mt-0.5 shrink-0" />
          <span>Showing {remotes.length} remotes. More exist in .git/config and are not listed.</span>
        </p>
      {/if}
      {#if remotesError}
        <p class="text-meta text-danger">{remotesError}</p>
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
            {@const setKey = `remote-seturl-${remote.name}`}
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
                <p class="mt-1 flex items-start gap-1.5 text-meta text-warn">
                  <AlertTriangle size={11} class="mt-0.5 shrink-0" />
                  <span class="min-w-0 break-all">
                    Pushes go elsewhere: <span class="font-mono">{remote.push_url}</span>
                  </span>
                </p>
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
                    editUrl = remote.fetch_url ?? "";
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
                    editingRemote = null;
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
                {#if armed?.kind === "remote" && (armed.key === pruneKey || armed.key === removeKey || armed.key === setKey)}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
                    Cancel
                  </button>
                {/if}
              </div>
              {#if editingRemote === remote.name}
                <form
                  class="mt-2 flex flex-wrap items-center gap-1.5"
                  onsubmit={(e) => {
                    e.preventDefault();
                    submitSetUrl(remote.name);
                  }}
                >
                  <input
                    class="gp-field min-w-0 flex-1 font-mono text-meta!"
                    bind:value={editUrl}
                    aria-label="New URL for {remote.name}"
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
                </form>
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
                  <p class="mt-1 text-meta text-danger">{renameError}</p>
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
          <p class="text-meta text-danger">{addError}</p>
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
        <p class="text-meta text-danger">{submodulesError}</p>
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
                {#if sub.orphaned}
                  <span class="gp-chip" data-tone="danger">
                    not in .gitmodules
                  </span>
                {/if}
              </div>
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
                {#if armed?.kind === "submodule" && armed.change.kind === "deinit" && armed.change.path === sub.path}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => (armed = null)}>
                    Cancel
                  </button>
                {/if}
              </div>
              {#if armed?.kind === "submodule" && armed.change.kind === "deinit" && armed.change.path === sub.path}
                <p class="mt-1.5 text-meta leading-relaxed text-danger">
                  {submoduleChangeConsequence(armed.change)}
                </p>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>

    <!-- Git LFS -->
    <section class="gp-card rounded-2xl p-4">
      <header class="mb-3 flex flex-wrap items-center gap-2">
        <HardDrive size={15} class="shrink-0 text-accent" />
        <h2 class="font-semibold text-textPrimary">Git LFS</h2>
        {#if lfsStatus}
          <span class="text-meta text-textMuted">{describeLfsSummary(lfsStatus)}</span>
        {/if}
        <div class="ml-auto flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            disabled={busy !== null || !repoPath}
            onclick={() => void executeLfs("lfs-pull", { kind: "pull", path: null, remote: null }, true)}
          >
            {#if busy === "lfs-pull"}<Loader2 size={11} class="animate-spin" />{:else}<Download size={11} />{/if}
            <span>Pull</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy !== null || !repoPath}
            onclick={() => void executeLfs("lfs-fetch", { kind: "fetch", path: null, remote: null }, true)}
          >
            {#if busy === "lfs-fetch"}<Loader2 size={11} class="animate-spin" />{/if}
            <span>Fetch</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy !== null || !repoPath}
            onclick={() => void executeLfs("lfs-push", { kind: "push", remote: null }, true)}
          >
            {#if busy === "lfs-push"}<Loader2 size={11} class="animate-spin" />{:else}<Upload size={11} />{/if}
            <span>Push</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy !== null || !repoPath}
            onclick={() => void executeLfs("lfs-prune", { kind: "prune" })}
          >
            {#if busy === "lfs-prune"}<Loader2 size={11} class="animate-spin" />{/if}
            <span>Prune</span>
          </button>
        </div>
      </header>

      {#if lfsProgress}
        <div class="mb-3 rounded-xl border border-edgeSoft px-3 py-2 text-meta" role="status" aria-live="polite">
          <div class="flex items-center justify-between gap-2 text-textSecondary">
            <span class="truncate font-mono">
              {lfsProgress.operation === "upload" ? "Uploading" : "Downloading"}
              {lfsProgress.path ?? shortOid(lfsProgress.oid)}
            </span>
            <span class="shrink-0 font-mono tabular-nums text-textMuted">
              {formatLfsSize(lfsProgress.bytes_transferred)} / {formatLfsSize(lfsProgress.bytes_total)}
              ({lfsProgress.objects_done}/{lfsProgress.objects_total})
            </span>
          </div>
          {#if lfsProgress.bytes_total > 0}
            {@const pct = Math.min(100, Math.round((lfsProgress.bytes_transferred / lfsProgress.bytes_total) * 100))}
            <div class="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-surfaceMuted">
              <div class="h-full bg-accent" style="width: {pct}%"></div>
            </div>
          {/if}
        </div>
      {/if}

      {#if lfsError}
        <p class="flex items-start gap-1.5 text-meta text-warn" role="alert">
          <AlertTriangle size={12} class="mt-0.5 shrink-0" />
          <span>{lfsError}</span>
        </p>
      {:else if !lfsLoaded}
        <Skeleton variant="text" count={2} />
      {:else if lfsStatus}
        {#if lfsStatus.endpoint}
          <p class="mb-3 truncate font-mono text-meta text-textMuted" title={lfsStatus.endpoint}>
            Endpoint: {lfsStatus.endpoint}
          </p>
        {/if}

        <!-- Tracked patterns (.gitattributes) -->
        <div class="mb-3 space-y-2">
          <form
            class="flex flex-wrap items-end gap-2"
            onsubmit={(event) => {
              event.preventDefault();
              if (lfsTrackPattern.trim()) {
                void executeLfs("lfs-track", { kind: "track", pattern: lfsTrackPattern.trim() });
              }
            }}
          >
            <label class="min-w-0 flex-1 text-meta text-textSecondary">
              Track pattern
              <input
                class="gp-field mt-1 w-full font-mono"
                bind:value={lfsTrackPattern}
                placeholder="*.psd, *.bin, assets/*.png"
                disabled={busy !== null}
              />
            </label>
            <button
              type="submit"
              class="gp-btn"
              data-size="sm"
              disabled={busy !== null || !lfsTrackPattern.trim()}
            >
              <Plus size={11} />
              <span>Track</span>
            </button>
          </form>

          {#if lfsStatus.tracked_patterns.length > 0}
            <div class="flex flex-wrap gap-1.5">
              {#each lfsStatus.tracked_patterns as pattern (pattern)}
                <span class="inline-flex items-center gap-1 rounded-lg border border-edgeSoft px-2 py-0.5 font-mono text-meta text-textSecondary">
                  <span>{pattern}</span>
                  <button
                    type="button"
                    class="text-textMuted hover:text-danger"
                    aria-label="Untrack {pattern}"
                    disabled={busy !== null}
                    onclick={() => void executeLfs(`lfs-untrack-${pattern}`, { kind: "untrack", pattern })}
                  >
                    <Trash2 size={11} />
                  </button>
                </span>
              {/each}
            </div>
          {:else}
            <p class="text-meta text-textMuted">No .gitattributes LFS tracking patterns yet.</p>
          {/if}
        </div>

        <!-- Tracked pointer objects -->
        {#if lfsStatus.objects.length > 0}
          <ul class="mb-3 space-y-1.5">
            {#each lfsStatus.objects.slice(0, 20) as obj (obj.path)}
              <li class="flex items-center justify-between gap-2 rounded-xl border border-edgeSoft px-3 py-1.5 text-meta">
                <div class="min-w-0">
                  <p class="truncate font-mono text-textPrimary">{obj.path}</p>
                  <p class="font-mono text-textMuted">
                    {shortOid(obj.oid)} · {formatLfsSize(obj.size)} · {obj.smudged ? "Checked out" : obj.downloaded ? "Cached" : "Pointer only"}
                  </p>
                </div>
                {#if !obj.smudged}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={busy !== null}
                    onclick={() => void executeLfs(`lfs-pull-${obj.path}`, { kind: "pull", path: obj.path, remote: null }, true)}
                  >
                    Pull
                  </button>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}

        <!-- LFS Locks -->
        <div class="mt-3 space-y-2 pt-1">
          <div class="flex items-center justify-between gap-2">
            <span class="inline-flex items-center gap-1.5 text-meta font-medium text-textSecondary">
              <Lock size={12} />
              <span>File locks</span>
              {#if lfsLocksLoaded}
                <span class="text-textMuted">({lfsLocks.length})</span>
              {/if}
            </span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy !== null || !repoPath}
              onclick={() => void executeLfs("lfs-list-locks", { kind: "list_locks", remote: null })}
            >
              <RefreshCw size={11} />
              <span>Refresh locks</span>
            </button>
          </div>

          <form
            class="flex flex-wrap items-end gap-2"
            onsubmit={(event) => {
              event.preventDefault();
              if (lfsLockPath.trim()) {
                void executeLfs("lfs-lock", { kind: "lock", path: lfsLockPath.trim(), remote: null });
              }
            }}
          >
            <label class="min-w-0 flex-1 text-meta text-textSecondary">
              Lock file path
              <input
                class="gp-field mt-1 w-full font-mono"
                bind:value={lfsLockPath}
                placeholder="assets/hero.png"
                disabled={busy !== null}
              />
            </label>
            <button
              type="submit"
              class="gp-btn"
              data-size="sm"
              disabled={busy !== null || !lfsLockPath.trim()}
            >
              <Lock size={11} />
              <span>Lock</span>
            </button>
          </form>

          {#if lfsLocks.length > 0}
            <ul class="space-y-1.5">
              {#each lfsLocks as lock (lock.id)}
                <li class="flex items-center justify-between gap-2 rounded-xl border border-edgeSoft px-3 py-1.5 text-meta">
                  <div class="min-w-0">
                    <p class="truncate font-mono text-textPrimary">{lock.path}</p>
                    <p class="text-textMuted">{lock.owner || "Locked"} · {lock.locked_at}</p>
                  </div>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={busy !== null}
                    onclick={() => void executeLfs(`lfs-unlock-${lock.id}`, { kind: "unlock", id: lock.id, force: false, remote: null })}
                  >
                    <Unlock size={11} />
                    <span>Unlock</span>
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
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
      </header>

      <form class="mb-3 space-y-2" onsubmit={(event) => { event.preventDefault(); void saveStash(); }}>
        <label class="block text-meta text-textSecondary">
          Stash message
          <input class="gp-field mt-1 w-full" bind:value={stashMessage} maxlength={4096} placeholder="What are you setting aside?" disabled={busy !== null} />
        </label>
        <div class="flex flex-wrap gap-3 text-meta text-textSecondary">
          <Checkbox label="Include untracked files" checked={includeUntracked} disabled={busy !== null} onchange={(next) => (includeUntracked = next)} />
          <Checkbox label="Keep staged changes" checked={keepIndex} disabled={busy !== null} onchange={(next) => (keepIndex = next)} />
          <Checkbox label="Only selected files" checked={stashSelectedOnly} disabled={busy !== null || changedPaths.length === 0} onchange={(next) => (stashSelectedOnly = next)} />
        </div>
        {#if stashSelectedOnly}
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
        <p class="text-meta text-textMuted">{keepIndex ? "Staged changes remain ready to commit. " : ""}Ignored files stay in the working tree.</p>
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
        <ul class="space-y-2">
          {#each stashEntries as entry (stashEntryKey(entry))}
            <li class="rounded-xl border border-edgeSoft px-3 py-2">
              <p class="truncate font-medium text-textPrimary">{stashTitle(entry)}</p>
              <p class="mt-0.5 font-mono text-meta text-textMuted">{stashSubtitle(entry)}</p>
              <div class="mt-2 flex flex-wrap items-center gap-1.5">
                <button type="button" class="gp-btn" data-size="sm" aria-expanded={previewKey === stashEntryKey(entry)} onclick={() => void previewStash(entry)}>{previewKey === stashEntryKey(entry) ? "Close preview" : "Preview"}</button>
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
              {#if previewKey === stashEntryKey(entry)}
                <div class="mt-3" aria-label="Stash preview">
                  {#if previewError}<p role="alert" class="text-meta text-danger">{previewError}</p>
                  {:else if preview}
                    {#if preview.truncated}<p class="mb-2 text-meta text-warn">Preview is incomplete. {preview.truncation_reason ?? "The diff exceeds the display limit."}</p>{/if}
                    <div class="h-80 overflow-hidden rounded-lg border border-edgeSoft"><LazyView load={loadCodeViewer} name="Stash preview" props={{ filePath: `stash-${entry.index}.diff`, content: preview.text, readOnly: true }} /></div>
                  {:else}<Skeleton variant="rect" height="20rem" />{/if}
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  </div>
</div>
