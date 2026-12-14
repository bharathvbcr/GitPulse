<script lang="ts">
  import { onMount } from "svelte";
  import { get } from "svelte/store";
  import { AlertTriangle, ExternalLink, RefreshCw, X } from "@lucide/svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { isTauri } from "../platform";
  import { formatError } from "../ui/formatError";
  import {
    claimPopoutHandoff,
    DIFF_SELECTION_CHANGED_EVENT,
    focusMainWindow,
    parsePopoutQuery,
    type DiffHandoffContext,
    type DiffSelectionBroadcast,
    type PopoutHandoffPayload,
    type PopoutKind,
    type TerminalHandoffContext,
  } from "../windowing/popout";
  import type { TerminalSessionRecord } from "../terminal/sessionRegistry";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  type ShellStatus = "loading" | "ready" | "invalid" | "error";

  let status = $state<ShellStatus>("loading");
  let kind = $state<PopoutKind | null>(null);
  let repoPath = $state<string | null>(null);
  let diffHandoff = $state<DiffHandoffContext | null>(null);
  let terminalHandoff = $state<TerminalHandoffContext | null>(null);
  let followMain = $state(true);
  let errorTitle = $state("");
  let errorDetail = $state("");

  async function applyDiffSelection(selection: {
    filePath?: string | null;
    commitId?: string | null;
    compareBase?: string | null;
    isStaged?: boolean;
    selectionKind?: "file" | "commit" | "range" | "compare" | null;
    ignoreWhitespace?: boolean;
  }): Promise<void> {
    if (typeof selection.ignoreWhitespace === "boolean") {
      repoStore.setIgnoreWhitespace(selection.ignoreWhitespace);
    }
    const selKind = selection.selectionKind;
    const filePath = selection.filePath ?? null;
    const commitId = selection.commitId ?? null;
    const compareBase = selection.compareBase ?? null;
    const isStaged = Boolean(selection.isStaged);

    if (selKind === "range" && filePath) {
      const [from, to] = filePath.split("...");
      if (from && to) {
        await repoStore.selectRangeDiff(from, to);
        return;
      }
    }
    if (selKind === "compare" && compareBase && commitId) {
      if (filePath) {
        await repoStore.selectCompareFileDiff(compareBase, commitId, filePath);
      } else {
        await repoStore.selectCompareDiff(compareBase, commitId);
      }
      return;
    }
    if (commitId && filePath) {
      await repoStore.selectCommitFileDiff(commitId, filePath);
      return;
    }
    if (commitId) {
      await repoStore.selectCommitDiff(commitId);
      return;
    }
    if (filePath) {
      await repoStore.selectFileDiff(filePath, isStaged);
    }
  }

  async function openTargetRepo(path: string): Promise<void> {
    if (get(repoStore).currentPath === path && !get(repoStore).error) {
      return;
    }
    const opened = await repoStore.openRepo(path);
    const repoError = get(repoStore).error;
    if (!opened || repoError) {
      throw new Error(repoError ?? `Could not open repository at ${path}.`);
    }
  }

  async function hydrateFromPayload(payload: PopoutHandoffPayload): Promise<void> {
    kind = payload.kind;
    repoPath = payload.repoPath;
    diffHandoff = payload.diff ?? null;
    terminalHandoff = payload.terminal ?? null;
    if (payload.diff && typeof payload.diff.followMain === "boolean") {
      followMain = payload.diff.followMain;
    }

    if (repoPath) {
      await openTargetRepo(repoPath);
    }
    if (kind === "diff" && diffHandoff) {
      await applyDiffSelection(diffHandoff);
    }
    status = "ready";
  }

  async function bootstrap(): Promise<void> {
    status = "loading";
    errorTitle = "";
    errorDetail = "";

    const search = typeof window !== "undefined" ? window.location.search : "";
    const parsed = parsePopoutQuery(search);
    if (!parsed) {
      status = "invalid";
      errorTitle = "Invalid detached window request";
      errorDetail = "This window URL is missing a valid detached view type (diff or terminal).";
      return;
    }

    let payload: PopoutHandoffPayload;
    if (parsed.token) {
      try {
        payload = await claimPopoutHandoff(parsed.token);
      } catch (err) {
        status = "invalid";
        errorTitle = "Handoff token expired or invalid";
        errorDetail = formatError(err);
        return;
      }
    } else {
      payload = {
        kind: parsed.kind,
        repoPath: parsed.repoPath,
        diff: null,
        terminal: null,
      };
    }

    try {
      await hydrateFromPayload(payload);
    } catch (err) {
      status = "error";
      errorTitle = "Could not open repository";
      errorDetail = formatError(err);
    }
  }

  async function retryOpen(): Promise<void> {
    if (!kind) {
      await bootstrap();
      return;
    }
    status = "loading";
    errorTitle = "";
    errorDetail = "";
    try {
      await hydrateFromPayload({
        kind,
        repoPath,
        diff: diffHandoff,
        terminal: terminalHandoff,
      });
    } catch (err) {
      status = "error";
      errorTitle = "Could not open repository";
      errorDetail = formatError(err);
    }
  }

  async function closeWindow(): Promise<void> {
    if (isTauri()) {
      try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        await getCurrentWindow().close();
        return;
      } catch {
        /* fall through to browser close */
      }
    }
    if (typeof window !== "undefined") {
      window.close();
    }
  }

  function handleToggleFollowMain(): void {
    followMain = !followMain;
    if (followMain) {
      toastStore.info("Following main window selection");
    }
  }

  async function handleIncomingDiffBroadcast(incoming: DiffSelectionBroadcast): Promise<void> {
    if (status !== "ready" || kind !== "diff" || !followMain) return;
    if (!incoming?.repoPath) return;
    try {
      if (incoming.repoPath !== repoPath || get(repoStore).currentPath !== incoming.repoPath) {
        repoPath = incoming.repoPath;
        await openTargetRepo(incoming.repoPath);
      }
      await applyDiffSelection(incoming);
    } catch (err) {
      toastStore.error(`Could not follow main selection: ${formatError(err)}`);
    }
  }

  onMount(() => {
    void bootstrap();

    let disposed = false;
    let unlistenTauri: (() => void) | null = null;

    const onWindowDiffSelection = (event: Event) => {
      const detail = (event as CustomEvent<DiffSelectionBroadcast | undefined>).detail;
      if (detail) void handleIncomingDiffBroadcast(detail);
    };
    window.addEventListener(DIFF_SELECTION_CHANGED_EVENT, onWindowDiffSelection);

    if (isTauri()) {
      void import("@tauri-apps/api/event")
        .then(({ listen }) =>
          listen<DiffSelectionBroadcast>(DIFF_SELECTION_CHANGED_EVENT, ({ payload }) => {
            if (!disposed && payload) {
              void handleIncomingDiffBroadcast(payload);
            }
          }),
        )
        .then((unlisten) => {
          if (disposed) unlisten();
          else unlistenTauri = unlisten;
        })
        .catch(() => {});
    }

    return () => {
      disposed = true;
      window.removeEventListener(DIFF_SELECTION_CHANGED_EVENT, onWindowDiffSelection);
      unlistenTauri?.();
    };
  });
</script>

{#if status === "loading"}
  <div
    class="flex h-full flex-1 flex-col items-center justify-center gap-3 bg-background p-6 text-center select-none"
    data-testid="popout-loading"
  >
    <Logo size={36} variant="badge" />
    <p class="text-xs font-medium text-textPrimary">Restoring detached view…</p>
    {#if repoPath}
      <p class="max-w-md truncate font-mono text-micro text-textMuted">{repoPath}</p>
    {/if}
  </div>
{:else if status === "invalid" || status === "error"}
  <div
    class="flex h-full flex-1 flex-col items-center justify-center bg-background p-6 select-none"
    data-testid="popout-recovery"
    data-status={status}
  >
    <div class="gp-card max-w-md w-full rounded-2xl border border-edge bg-surface p-6 shadow-float flex flex-col items-center text-center gap-4">
      <div class="flex h-10 w-10 items-center justify-center rounded-xl border border-danger/35 bg-danger/10 text-danger">
        <AlertTriangle size={20} />
      </div>
      <div class="space-y-1">
        <h1 class="text-sm font-semibold text-textPrimary">{errorTitle}</h1>
        <p class="text-xs text-textMuted leading-relaxed">{errorDetail}</p>
      </div>
      <div class="flex flex-wrap items-center justify-center gap-2 pt-1">
        {#if status === "error"}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-testid="popout-retry-btn"
            onclick={() => void retryOpen()}
          >
            <RefreshCw size={13} />
            <span>Retry</span>
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-testid="popout-focus-main-btn"
          onclick={() => void focusMainWindow({ repoPath })}
        >
          <ExternalLink size={13} />
          <span>Focus main</span>
        </button>
        <button
          type="button"
          class="gp-btn text-textMuted"
          data-testid="popout-close-btn"
          onclick={() => void closeWindow()}
        >
          <X size={13} />
          <span>Close window</span>
        </button>
      </div>
    </div>
  </div>
{:else if kind === "diff"}
  <main class="flex-1 min-h-0 flex flex-col">
    <LazyView
      load={loadDiffViewer}
      name="Detached Diff"
      props={{
        detached: true,
        followMain,
        onToggleFollowMain: handleToggleFollowMain,
        onFocusMain: () => void focusMainWindow({ repoPath: repoPath ?? $repoStore.currentPath }),
        initialViewMode: diffHandoff?.viewMode,
      }}
    />
  </main>
{:else if kind === "terminal"}
  <main class="flex-1 min-h-0 flex flex-col">
    <LazyView
      load={loadTerminalPanel}
      name="Detached Terminal"
      props={{
        repoPath: repoPath ?? $repoStore.currentPath,
        visible: true,
        detached: true,
        initialSession: terminalHandoff,
        checkouts: $repoStore.openTabs,
        onFocusMain: () => void focusMainWindow({ repoPath: repoPath ?? $repoStore.currentPath }),
        onOpenGlobalAgents: () =>
          void focusMainWindow({
            surface: "agents",
            repoPath: repoPath ?? $repoStore.currentPath,
          }),
        onAskMavi: (prompt: string) =>
          void focusMainWindow({
            surface: "repository",
            tab: "mavi",
            repoPath: repoPath ?? $repoStore.currentPath,
            maviPrompt: prompt,
          }),
        onOpenInCodeView: (path: string, line: number | null) =>
          void focusMainWindow({
            surface: "repository",
            tab: "code",
            repoPath: repoPath ?? $repoStore.currentPath,
            filePath: path,
            line,
          }),
        onOpenExternalInCodeView: (rootPath: string, filePath: string, line: number | null) =>
          void focusMainWindow({
            surface: "repository",
            tab: "code",
            repoPath: rootPath,
            filePath,
            line,
          }),
        onOpenExplorerPage: () =>
          void focusMainWindow({
            surface: "repository",
            tab: "code",
            repoPath: repoPath ?? $repoStore.currentPath,
          }),
        onGoToSession: async (session: TerminalSessionRecord) => {
          const ok = await focusMainWindow({
            surface: "repository",
            repoPath: session.repoPath,
            sessionId: session.sessionId ?? null,
          });
          return ok ? { ok: true as const } : { ok: false as const, reason: "unavailable" as const };
        },
      }}
    />
  </main>
{/if}
