<script lang="ts">
  /**
   * A browser session: the terminal-dock tab that shows a local dev server's
   * page. The page itself is a native webview laid over this component's
   * content area (`src-tauri/src/browser`), so this component's job is the
   * address bar and keeping that view exactly where the area is, and only
   * while it can be seen:
   *
   * - placed in window points, measured from the area and scaled by the page
   *   zoom actually in effect (`uiScale.pageZoom`);
   * - hidden whenever the tab is off screen (another tab, Console mode, a
   *   hidden dock or repository) and whenever something of GitPulse's own is
   *   drawn over the area, because a native view sits above the whole page
   *   and would cover a menu or dialog. Anything portaled to the body (every
   *   menu, dialog and toast) is found by its box, at any size; anything else
   *   by hit-testing a grid at most 64px apart (a ninth of the area on a
   *   larger one), so an unportaled overlay smaller than that, or one that
   *   ignores the pointer, can be missed. The view hides a frame or two after
   *   the overlay paints;
   * - closed when the tab closes; a main-page reload closes it from the
   *   backend (`desktop::handle_page_load`), and sessions are not restored.
   *
   * While the page has keyboard focus it receives the keys, so the dock's
   * chords do not fire there; click the address bar or the tab strip first.
   */
  import { onDestroy, onMount, tick } from "svelte";
  import { get } from "svelte/store";
  import { CircleAlert, ArrowLeft, ArrowRight, Camera, CornerUpLeft, Crosshair, ExternalLink, FileCodeCorner, Globe, LoaderCircle, RefreshCw, RotateCw, Server } from "@lucide/svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { openExternal } from "../desktop/openExternal";
  import { invoke } from "../ipc/invoke";
  import { pageZoom } from "../ui/uiScale";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { describeError } from "../ui/copy/describeFailure";
  import { currentRepoPath } from "../stores/repoStore";
  import { CONTEXT_UNKNOWN, type ContextRead } from "../terminal/sessionContext";
  import {
    browserIpc,
    createSnapshotDriftRefresher,
    cropSnapshotToElementBase64,
    hasPickSnapshotDrifted,
    isLoopbackUrl,
    isOccluded,
    lastAddress,
    normalizeAddress,
    onPageEvents,
    overlapsRect,
    paneShown,
    rememberAddress,
    sameBounds,
    samplePoints,
    toWindowPoints,
    unreachableMessage,
    pageEventsReady,
    type BrowserDomEdit,
    type BrowserEditBatchResult,
    type BrowserElementPick,
    type BrowserSnapshotPreview,
    type HistoryStep,
    type LocalServerDiscovery,
    type PageEvent,
    type PaneBounds,
    type PickSnapshotBaseline,
  } from "../browser/browserSession";
  import {
    annotateSnapshotWithPicksBase64,
    buildEditManifest,
    type ElementHandoffPayload,
    type PickerCaptureMode,
    type PickerSendTarget,
  } from "../browser/elementPicker";
  import { pickRecipient, recipientChoice, recipientDirectory, recipientLabel } from "../terminal/recipient";
  import BrowserElementPicker from "./BrowserElementPicker.svelte";

  let {
    tabId,
    repoPath = null,
    onscreen = false,
    onTitle,
    initialUrl,
    onUrl,
    onPageState,
    onSendToAgent,
  }: {
    tabId: string;
    /** Worktree path this browser session is bound to (`tab.checkout ?? repoPath`). */
    repoPath?: string | null;
    /** This tab's pane is the one (or one of the split panes) on screen. */
    onscreen?: boolean;
    /** The page's title, for the tab strip. */
    onTitle?: (title: string) => void;
    /** Opened as soon as the tab mounts: an agent's or a link's request. */
    initialUrl?: string;
    /** The address the page last loaded, for the tab (`setTabUrl`). */
    onUrl?: (url: string) => void;
    /** Emits page loading and error transitions for tab/pane header status. */
    onPageState?: (state: { loading: boolean; error: string | null }) => void;
    /**
     * Routes inspected DOM elements or a viewport snapshot to the active Mavi thread or coding agent.
     * Returns why nothing was sent (or a staging warning), or undefined on success.
     */
    onSendToAgent?: (payload: ElementHandoffPayload) => string | void | undefined;
  } = $props();

  const activeRepoPath = $derived(repoPath ?? $currentRepoPath ?? null);

  function requireRepoPath(): string {
    const target = activeRepoPath?.trim();
    if (!target) {
      throw new Error("Open a trusted repository before using a browser session.");
    }
    return target;
  }

  let address = $state(lastAddress());
  let editing = $state(false);
  let loading = $state(false);
  let capturing = $state(false);
  let picking = $state(false);
  let inspecting = $state(false);
  let pickPreview = $state.raw<BrowserSnapshotPreview | null>(null);
  let pickSnapshotVersion = $state(0);
  let pickSyncPending = $state(false);
  let pickSnapshotBaseline: PickSnapshotBaseline | null = null;
  let lastPickTarget = $state<PickerSendTarget | undefined>(undefined);
  let error = $state<string | null>(null);
  let externalError = $state<string | null>(null);
  /** Nothing answered at the last address (`unreachable`): Reload loads it again. */
  let unreachable = $state(false);
  let opened = $state(false);
  let occluded = $state(false);
  // Raw: always replaced whole, and handed to the backend as a plain object.
  let bounds = $state.raw<PaneBounds | null>(null);
  let host = $state<HTMLDivElement | null>(null);
  let addressInput = $state<HTMLInputElement | null>(null);
  let disposed = false;
  let opening = false;

  const shown = $derived(paneShown({ opened, onscreen, occluded, picking, bounds }));
  const liveTerminalAgent = $derived.by(() => {
    const repo = $currentRepoPath;
    const candidates = repo
      ? ($recipientDirectory[repo] ?? [])
      : Object.values($recipientDirectory).flat();
    const stickyId = repo ? ($recipientChoice[repo] ?? null) : null;
    // Same rule TerminalPanel.sendElementHandoff applies: never a raw shell tab.
    return pickRecipient(candidates, { checkout: repo ?? null, stickyId, allowShell: false });
  });
  const terminalAgentLabel = $derived(liveTerminalAgent ? recipientLabel(liveTerminalAgent) : null);

  /**
   * Every command to this session's pane, in order. They are separate async
   * IPC calls, so without the queue a quick hide-then-show could land shown
   * and then hidden.
   */
  let queue: Promise<void> = Promise.resolve();
  /** Queues `op`; resolves once it has run. A failure is shown, never thrown. */
  function send(op: () => Promise<void>): Promise<void> {
    queue = queue
      .then(() => (disposed ? undefined : op()))
      .catch((cause: unknown) => {
        if (!disposed) {
          loading = false;
          unreachable = false;
          error = describeError(cause, "browser");
        }
      });
    return queue;
  }

  let sentBounds: PaneBounds | null = null;
  let sentVisible: boolean | null = null;

  function measure() {
    if (!host || disposed) return;
    const rect = host.getBoundingClientRect();
    const next = toWindowPoints(rect, get(pageZoom));
    if (!sameBounds(bounds, next)) bounds = next;
    occluded = onscreen && opened
      ? coveredByPortal(host, rect) || isOccluded(host, samplePoints(rect), (x, y) => document.elementFromPoint(x, y))
      : false;
  }

  /**
   * Menus, dialogs and toasts are portaled to the body (`dom/portal.ts`), so
   * any visible body child that is not the app and overlaps the area covers
   * it, however small — including one that ignores the pointer, which the
   * hit-test cannot see.
   */
  function coveredByPortal(el: HTMLElement, rect: DOMRect): boolean {
    for (const child of document.body.children) {
      if (child.contains(el)) continue;
      const style = getComputedStyle(child);
      if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") continue;
      if (overlapsRect(rect, child.getBoundingClientRect())) return true;
    }
    return false;
  }

  let frame = 0;
  function schedule() {
    if (frame || disposed || typeof requestAnimationFrame === "undefined") return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      measure();
    });
  }

  // Size, window and zoom changes, for as long as the area exists.
  $effect(() => {
    const el = host;
    if (!el) return;
    measure();
    const resize = new ResizeObserver(schedule);
    resize.observe(el);
    window.addEventListener("resize", schedule);
    window.addEventListener("scroll", schedule, true);
    const unzoom = pageZoom.subscribe(schedule);
    return () => {
      resize.disconnect();
      window.removeEventListener("resize", schedule);
      window.removeEventListener("scroll", schedule, true);
      unzoom();
    };
  });

  // While the view could be on screen: overlays coming and going anywhere in
  // the document, and moves no resize reports (a neighbour's transition).
  $effect(() => {
    if (!opened || !onscreen) {
      occluded = false;
      return;
    }
    schedule();
    const mutations = new MutationObserver(schedule);
    mutations.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["class", "style", "open", "hidden", "aria-hidden"],
    });
    // Stops while the window is hidden, like every recurring UI timer.
    const stopSettle = createAdaptiveTimer(schedule, 500);
    return () => {
      mutations.disconnect();
      stopSettle();
    };
  });

  $effect(() => {
    const next = bounds;
    if (!opened || !next || sameBounds(sentBounds, next)) return;
    sentBounds = next;
    void send(() => browserIpc.setBounds(tabId, next));
  });

  $effect(() => {
    const visible = shown;
    if (!opened || sentVisible === visible) return;
    sentVisible = visible;
    void send(() => browserIpc.setVisible(tabId, visible));
  });

  let terminated = $state(false);
  let discoveringServers = $state(false);
  let serverDiscovery = $state<LocalServerDiscovery | null>(null);
  let discoveryError = $state<string | null>(null);
  let discoverySeq = 0;

  async function refreshLocalServers(targetRepoPath = activeRepoPath) {
    const seq = ++discoverySeq;
    discoveringServers = true;
    discoveryError = null;
    try {
      const result = await browserIpc.discoverLocalServers(targetRepoPath);
      if (!disposed && seq === discoverySeq) {
        serverDiscovery = result;
      }
    } catch (cause) {
      if (!disposed && seq === discoverySeq) {
        serverDiscovery = null;
        discoveryError = `Couldn't detect local servers: ${describeError(cause, "browser")}`;
      }
    } finally {
      if (!disposed && seq === discoverySeq) {
        discoveringServers = false;
      }
    }
  }

  function openServerUrl(url: string) {
    address = url;
    terminated = false;
    void submit();
  }

  $effect(() => {
    const repo = activeRepoPath;
    if (!opened && onscreen && (!initialUrl || terminated)) {
      void refreshLocalServers(repo);
    }
  });

  $effect(() => {
    onPageState?.({ loading, error });
  });

  function onPage(event: PageEvent) {
    switch (event.kind) {
      case "loading":
        terminated = false;
        unreachable = false;
        loading = true;
        error = null;
        externalError = null;
        if (!editing) address = event.url;
        if (event.url !== "about:blank") onUrl?.(event.url);
        break;
      case "loaded":
        terminated = false;
        unreachable = false;
        loading = false;
        if (!editing) address = event.url;
        if (event.url !== "about:blank") {
          rememberAddress(event.url);
          onUrl?.(event.url);
        }
        break;
      case "title":
        if (event.title.trim()) onTitle?.(event.title);
        break;
      case "refused":
        loading = false;
        unreachable = false;
        error = `Blocked ${event.url.slice(0, 200)}: browser sessions open local development servers only.`;
        break;
      case "subresource_blocked":
        error = `Blocked external request to ${event.host.slice(0, 200)}: browser sessions allow local addresses only.`;
        break;
      case "unreachable":
        loading = false;
        unreachable = true;
        error = unreachableMessage(event.url);
        break;
      case "terminated":
        loading = false;
        unreachable = false;
        terminated = true;
        error = "The browser page process stopped unexpectedly. Reload to restart it.";
        sentVisible = false;
        sentBounds = null;
        cancelPickElement();
        if (opened) {
          opened = false;
          void send(() => browserIpc.close(tabId).catch(() => {}));
        }
        break;
    }
  }

  onMount(() => {
    const stop = onPageEvents(tabId, onPage);
    if (initialUrl) {
      address = initialUrl;
      // Once laid out, so the page opens where the tab is.
      void tick().then(() => submit());
    }
    return stop;
  });

  async function submit(event?: Event) {
    event?.preventDefault();
    const url = normalizeAddress(address);
    if (!url) return;
    error = null;
    terminated = false;
    unreachable = false;
    editing = false;
    cancelPickElement();
    addressInput?.blur();
    if (opened) {
      await pageEventsReady();
      await send(async () => {
        const targetRepo = requireRepoPath();
        await browserIpc.navigate(tabId, url, targetRepo);
        if (url !== "about:blank") onUrl?.(url);
      });
      return;
    }
    if (opening) return;
    opening = true;
    await pageEventsReady();
    measure();
    const at = bounds ?? { x: 0, y: 0, width: 0, height: 0 };
    try {
      await send(async () => {
        const targetRepo = requireRepoPath();
        await browserIpc.open(tabId, url, at, targetRepo);
        // wry shows a new view at once; hide it again if it should not be.
        opened = true;
        sentBounds = at;
        sentVisible = true;
        rememberAddress(url);
        if (url !== "about:blank") onUrl?.(url);
      });
    } finally {
      opening = false;
    }
  }

  function step(to: HistoryStep) {
    cancelPickElement();
    // After nothing answered there is no loaded page to reload: load the address again.
    if (to === "reload" && (unreachable || (!opened && terminated))) {
      void submit();
      return;
    }
    if (opened) {
      void send(async () => {
        const targetRepo = requireRepoPath();
        await browserIpc.go(tabId, to, targetRepo);
      });
    }
  }

  function cancelPickElement() {
    pickDriftRefresher.cancel();
    pickSnapshotBaseline = null;
    pickSyncPending = false;
    picking = false;
    pickPreview = null;
  }

  function escapeToWaylode() {
    editing = false;
    addressInput?.blur();
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent("gitpulse:escape-browser", { detail: { tabId } }));
    }
  }

  function onAddressKey(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      escapeToWaylode();
    }
  }

  function onRootKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || picking) return;
    if ((event.metaKey || event.ctrlKey) && event.shiftKey && event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      escapeToWaylode();
    }
  }

  onDestroy(() => {
    disposed = true;
    pickDriftRefresher.dispose();
    if (frame) cancelAnimationFrame(frame);
    // Behind anything still queued, so an open in flight is closed after it
    // lands; a page already closed (the tab's ×) is not closed twice.
    void queue.then(() => (opened ? browserIpc.close(tabId) : undefined)).catch(() => {});
  });

  /** Ends the session: the page is closed and the view removed. */
  export async function close(): Promise<void> {
    await queue;
    await browserIpc.close(tabId);
    opened = false;
  }

  /** The tab was brought forward: a session with no page yet wants an address. */
  /**
   * Shows `url` here: the page loads it again if it is already on it (an
   * agent asking again after an edit wants the change), and a session not yet
   * opened opens on it.
   */
  export async function show(url: string): Promise<void> {
    address = url;
    await submit();
  }

  /** The address bar's address in the system browser, restricted to loopback URLs. */
  async function openOutside() {
    const url = normalizeAddress(address);
    if (!url) return;
    if (!isLoopbackUrl(url)) {
      externalError = `Blocked ${url.slice(0, 200)}: browser sessions open local development servers only.`;
      return;
    }
    externalError = null;
    try {
      await openExternal(url);
    } catch (cause) {
      externalError = `Couldn't open ${url} in your browser. ${describeError(cause, "browser")}`;
    }
  }

  /** Captures a native WKWebView PNG screenshot and sends it as a typed handoff payload. */
  async function snapshotToAgent() {
    if (!opened || capturing || inspecting || !onSendToAgent) return;
    capturing = true;
    error = null;
    try {
      const targetRepo = requireRepoPath();
      const pngPath = await browserIpc.snapshot(tabId, targetRepo);
      onSendToAgent({
        picks: [],
        captureMode: "annotated",
        note: "",
        includeStyles: false,
        includeAncestors: false,
        imagePath: pngPath,
        imageBase64: null,
        imageMimeType: "image/png",
        imageSizeBytes: null,
        previewDataUrl: null,
      });
    } catch (cause) {
      if (!disposed) error = `Couldn't capture the snapshot: ${describeError(cause, "browser")}`;
    } finally {
      if (!disposed) capturing = false;
    }
  }

  /** Freezes a snapshot overlay over the hidden WKWebView so inspecting picks a DOM element. */
  async function togglePickElement() {
    if (!opened || capturing || inspecting) return;
    if (picking) {
      cancelPickElement();
      return;
    }
    capturing = true;
    error = null;
    try {
      const targetRepo = requireRepoPath();
      const preview = await browserIpc.snapshotPreview(tabId, targetRepo);
      if (!disposed) {
        pickPreview = preview;
        pickSnapshotBaseline = { domRevision: preview.dom_revision };
        picking = true;
      }
    } catch (cause) {
      if (!disposed) error = `Couldn't start the element picker: ${describeError(cause, "browser")}`;
    } finally {
      if (!disposed) capturing = false;
    }
  }

  async function inspectPickPoint(
    x: number,
    y: number,
    viewportWidth: number,
    viewportHeight: number,
    options?: {
      stackIndex?: number;
      ancestorDepth?: number;
      selector?: string;
      query?: string;
      frameUrl?: string;
      shadowHost?: string;
    },
  ): Promise<BrowserElementPick> {
    const targetRepo = requireRepoPath();
    const pick = await browserIpc.inspectPoint(tabId, x, y, viewportWidth, viewportHeight, targetRepo, options);
    if (!disposed && picking && pickSnapshotBaseline) {
      if (hasPickSnapshotDrifted(pickSnapshotBaseline, pick)) {
        pickDriftRefresher.notifyDrift();
      } else {
        if (
          (pickSnapshotBaseline.domRevision === undefined || pickSnapshotBaseline.domRevision === 0) &&
          pick.dom_revision &&
          pick.dom_revision > 0
        ) {
          pickSnapshotBaseline.domRevision = pick.dom_revision;
        }
        if (pickSnapshotBaseline.scrollX === undefined && Number.isFinite(pick.scroll_x)) {
          pickSnapshotBaseline.scrollX = pick.scroll_x;
        }
        if (pickSnapshotBaseline.scrollY === undefined && Number.isFinite(pick.scroll_y)) {
          pickSnapshotBaseline.scrollY = pick.scroll_y;
        }
        if (pickSnapshotBaseline.viewportWidth === undefined && Number.isFinite(pick.viewport_width)) {
          pickSnapshotBaseline.viewportWidth = pick.viewport_width;
        }
        if (pickSnapshotBaseline.viewportHeight === undefined && Number.isFinite(pick.viewport_height)) {
          pickSnapshotBaseline.viewportHeight = pick.viewport_height;
        }
      }
    }
    return pick;
  }

  async function refreshPickSnapshot() {
    if (!opened || !picking || capturing || inspecting) return;
    capturing = true;
    error = null;
    try {
      await send(async () => {
        if (!opened || !picking) return;
        try {
          const targetRepo = requireRepoPath();
          sentVisible = true;
          await browserIpc.setVisible(tabId, true);
          await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
          const fresh = await browserIpc.snapshotPreview(tabId, targetRepo);
          if (!disposed && picking) {
            pickPreview = fresh;
            pickSnapshotBaseline = { domRevision: fresh.dom_revision };
            pickSnapshotVersion++;
          }
        } finally {
          if (!disposed && opened && !shown) {
            await browserIpc.setVisible(tabId, false).catch(() => {});
            sentVisible = false;
          }
        }
      });
    } finally {
      if (!disposed) capturing = false;
    }
  }

  const pickDriftRefresher = createSnapshotDriftRefresher({
    debounceMs: 250,
    cooldownMs: 1000,
    onRefresh: refreshPickSnapshot,
    onPendingChange: (pending) => {
      if (!disposed) pickSyncPending = pending;
    },
  });

  let effectiveRepoPath = $derived(repoPath ?? $currentRepoPath);

  async function applyPickEdits(edits: BrowserDomEdit[]): Promise<BrowserEditBatchResult | undefined> {
    if (!opened || !picking || capturing || inspecting) return undefined;
    capturing = true;
    error = null;
    let outcome: BrowserEditBatchResult | undefined;
    try {
      await send(async () => {
        if (!opened || !picking) return;
        const result = await browserIpc.applyEditBatch(tabId, edits, requireRepoPath());
        outcome = result;
        if (!disposed && picking && result.snapshot) {
          pickDriftRefresher.cancel();
          pickPreview = result.snapshot;
          pickSnapshotBaseline = { domRevision: result.snapshot.dom_revision };
          pickSnapshotVersion++;
        }
      });
    } finally {
      if (!disposed) capturing = false;
    }
    return outcome;
  }

  async function resetPickEdits(): Promise<BrowserSnapshotPreview | undefined> {
    if (!opened || !picking || capturing || inspecting) return undefined;
    capturing = true;
    error = null;
    let fresh: BrowserSnapshotPreview | undefined;
    try {
      await send(async () => {
        if (!opened || !picking) return;
        const snapshot = await browserIpc.resetEdits(tabId, requireRepoPath());
        fresh = snapshot;
        if (!disposed && picking) {
          pickDriftRefresher.cancel();
          pickPreview = snapshot;
          pickSnapshotBaseline = { domRevision: snapshot.dom_revision };
          pickSnapshotVersion++;
        }
      });
    } finally {
      if (!disposed) capturing = false;
    }
    return fresh;
  }

  function extractBase64FromDataUrl(dataUrl: string): string | null {
    const comma = dataUrl.indexOf(",");
    if (comma < 0) return null;
    const raw = dataUrl.slice(comma + 1).trim();
    return raw.length > 0 ? raw : null;
  }

  function decodedBase64Bytes(b64: string): number {
    const trimmed = b64.trim();
    const padding = trimmed.endsWith("==") ? 2 : trimmed.endsWith("=") ? 1 : 0;
    return Math.max(0, Math.floor((trimmed.length * 3) / 4) - padding);
  }

  async function confirmPickSend(payload: {
    picks: BrowserElementPick[];
    captureMode: PickerCaptureMode;
    note: string;
    includeStyles: boolean;
    stagedEdits?: BrowserDomEdit[];
    target?: PickerSendTarget;
  }): Promise<string | void> {
    const { picks, captureMode, note, includeStyles, stagedEdits = [], target } = payload;
    if (!onSendToAgent || picks.length === 0 || !pickPreview) return;
    if (target) lastPickTarget = target;
    const snapshot = pickPreview;
    inspecting = true;
    error = null;
    try {
      let imagePath: string | null = null;
      let imageBase64: string | null = null;
      let previewDataUrl: string | null = null;
      let cropSaveError: string | null = null;
      if (captureMode !== "none") {
        imagePath = snapshot.path;
        const encoded =
          captureMode === "annotated" || picks.length > 1
            ? await annotateSnapshotWithPicksBase64(snapshot.data_url, picks)
            : await cropSnapshotToElementBase64(snapshot.data_url, picks[0]);
        if (encoded) {
          imageBase64 = encoded;
          previewDataUrl = `data:image/png;base64,${encoded}`;
          try {
            const targetRepo = requireRepoPath();
            imagePath = await invoke<string>("cmd_terminal_save_clipboard_image", {
              tabId,
              pngBase64: encoded,
              repoPath: targetRepo,
            });
          } catch (cause) {
            imagePath = snapshot.path;
            cropSaveError = describeError(cause, "browser");
          }
        } else {
          imageBase64 = extractBase64FromDataUrl(snapshot.data_url);
          previewDataUrl = snapshot.data_url;
        }
      }
      let editManifestPath: string | null = null;
      let manifestSaveError: string | null = null;
      if (stagedEdits.length > 0 && effectiveRepoPath) {
        try {
          const manifest = buildEditManifest(picks, stagedEdits, {
            note,
            snapshotPath: imagePath,
          });
          editManifestPath = await browserIpc.saveEditManifest(effectiveRepoPath, tabId, manifest);
        } catch (cause) {
          manifestSaveError = describeError(cause, "browser");
        }
      }
      const handoff: ElementHandoffPayload = {
        picks,
        captureMode,
        note,
        includeStyles,
        includeAncestors: includeStyles,
        imagePath,
        imageBase64,
        imageMimeType: captureMode !== "none" ? "image/png" : null,
        imageSizeBytes: imageBase64 ? decodedBase64Bytes(imageBase64) : null,
        previewDataUrl,
        editManifestPath,
        stagedEdits,
        ...(target ? { target } : {}),
      };
      if (!disposed) {
        cancelPickElement();
        if (manifestSaveError) {
          error = `Sent edits inline; couldn't write edit manifest: ${manifestSaveError}`;
        } else if (cropSaveError) {
          error = `Attached the full snapshot; couldn't save the element screenshot: ${cropSaveError}`;
        }
        return onSendToAgent(handoff) ?? undefined;
      }
    } catch (cause) {
      if (!disposed) {
        cancelPickElement();
        error = `Couldn't inspect the element: ${describeError(cause, "browser")}`;
      }
    } finally {
      if (!disposed) inspecting = false;
    }
  }

  export function reveal() {
    schedule();
    if (!opened) addressInput?.focus();
  }

  /** A browser session runs no process, so there is no job to read. */
  export function readContext(): Promise<ContextRead> {
    return Promise.resolve(CONTEXT_UNKNOWN);
  }

  /** The terminal's view chords (text size, find) have nothing to act on here. */
  export function handleViewChord(_event: KeyboardEvent): boolean {
    return false;
  }
</script>

<!-- Justified: the root only catches Cmd/Ctrl+Shift+Escape bubbling from the
     address field and toolbar buttons inside it, to hand focus back to Waylode;
     it is not a focus stop and every control keeps its own keyboard handling. -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="h-full flex flex-col min-h-0" data-browser-session={tabId} onkeydown={onRootKeydown}>
  <form class="shrink-0 flex items-center gap-1 px-2 h-8" onsubmit={submit}>
    <button type="button" class="gp-icon-btn" aria-label="Back" title="Back" disabled={!opened} onclick={() => step("back")}><ArrowLeft size={13} /></button>
    <button type="button" class="gp-icon-btn" aria-label="Forward" title="Forward" disabled={!opened} onclick={() => step("forward")}><ArrowRight size={13} /></button>
    <button type="button" class="gp-icon-btn" aria-label="Reload" title="Reload" disabled={!opened && !terminated} onclick={() => step("reload")}>
      {#if loading}<LoaderCircle size={13} class="animate-spin" />{:else}<RotateCw size={13} />{/if}
    </button>
    <input
      bind:this={addressInput}
      bind:value={address}
      aria-label="Address"
      placeholder="localhost:3000"
      spellcheck="false"
      autocomplete="off"
      maxlength="2048"
      class="flex-1 min-w-0 bg-background border border-border rounded px-2 py-0.5 text-meta font-mono"
      onfocus={() => (editing = true)}
      onblur={() => (editing = false)}
      onkeydown={onAddressKey}
    />
    <button type="submit" class="gp-btn text-meta!" data-size="sm">{opened ? "Go" : "Open"}</button>
    {#if opened}
      <button
        type="button"
        class="gp-icon-btn {picking ? 'text-accent bg-accent/15' : ''}"
        aria-label="Pick element for agent"
        aria-pressed={picking}
        title={picking
          ? "Cancel element picker (Esc)"
          : onSendToAgent
            ? "Inspect page elements or send them to the active agent"
            : "Inspect page elements"}
        data-testid="browser-pick-element"
        disabled={capturing || inspecting}
        onclick={() => void togglePickElement()}
      >
        {#if inspecting}<LoaderCircle size={13} class="animate-spin" />{:else}<Crosshair size={13} />{/if}
      </button>
    {/if}
    {#if onSendToAgent}
      <button
        type="button"
        class="gp-icon-btn"
        aria-label="Snapshot to agent"
        title="Capture viewport screenshot and attach to active agent"
        disabled={!opened || capturing || inspecting}
        onclick={() => void snapshotToAgent()}
      >
        {#if capturing && !picking}<LoaderCircle size={13} class="animate-spin" />{:else}<Camera size={13} />{/if}
      </button>
    {/if}
    <button type="button" class="gp-icon-btn" aria-label="Open in your browser" title="Open this address in your system browser" onclick={() => void openOutside()}><ExternalLink size={13} /></button>
    <button
      type="button"
      class="gp-btn px-1.5! text-micro! text-textMuted hover:text-textPrimary shrink-0"
      data-size="sm"
      data-testid="browser-focus-escape"
      aria-label="Return focus to Waylode"
      title="Return focus to Waylode navigation ({shortcutTextLabel('⌃`', $hostPlatform.os)} toggles dock · Esc in address bar)"
      onclick={escapeToWaylode}
    >
      <CornerUpLeft size={11} />
      <span class="hidden sm:inline">Waylode</span>
      <span class="gp-keycap text-micro" data-testid="browser-escape-hint">{shortcutTextLabel("⌃`", $hostPlatform.os)}</span>
    </button>
  </form>
  {#if externalError || (error && !terminated)}
    <div class="shrink-0 px-3 py-1 bg-danger/10 text-danger text-meta flex items-start gap-1.5" role="alert" data-testid="browser-session-error">
      <CircleAlert size={12} class="shrink-0 mt-0.5" />
      <span class="flex-1" style="overflow-wrap:anywhere">{externalError ?? error}</span>
      {#if !externalError && unreachable}
        <button type="button" class="text-xs underline hover:text-textPrimary" data-testid="browser-session-retry" onclick={() => step("reload")}>Try again</button>
      {/if}
      <button type="button" class="text-xs hover:text-textPrimary" aria-label="Dismiss" onclick={() => { if (externalError) { externalError = null; } else { error = null; unreachable = false; } }}>✕</button>
    </div>
  {/if}
  <div bind:this={host} class="relative flex-1 min-h-0" data-browser-host>
    {#if !opened}
      <div class="h-full flex flex-col items-center justify-center gap-3 p-4 text-center text-textMuted text-xs overflow-auto">
        {#if terminated}
          <div class="flex flex-col items-center gap-2" role="alert" data-testid="browser-session-terminated">
            <CircleAlert size={18} class="text-danger" />
            <span class="text-text">The browser page stopped unexpectedly.</span>
            <div class="flex items-center gap-2">
              <button type="button" class="gp-btn" data-size="sm" onclick={() => submit()}>
                <RotateCw size={12} />
                <span>Reload page</span>
              </button>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => refreshLocalServers()}>
                <span>Scan servers</span>
              </button>
            </div>
          </div>
        {:else}
          <Globe size={18} />
          <span>Open a local development server, like <code>localhost:3000</code> or just <code>5173</code>.</span>
          <span class="text-micro max-w-sm">The page runs in its own browser with no access to Waylode and its own storage. Only localhost addresses open; sessions close when the window reloads.</span>
        {/if}

        {#if (serverDiscovery?.servers.length ?? 0) > 0 || serverDiscovery?.run_script}
          <div class="w-full max-w-md border border-border rounded bg-background/60 p-2.5 text-left space-y-2">
            <div class="flex items-center justify-between gap-2 gp-label">
              <span class="flex items-center gap-1"><Server size={11} /> Local servers</span>
              <button
                type="button"
                class="gp-icon-btn"
                aria-label="Refresh local servers"
                title="Refresh local servers"
                disabled={discoveringServers}
                onclick={() => refreshLocalServers()}
              >
                <RefreshCw size={11} class={discoveringServers ? "animate-spin" : ""} />
              </button>
            </div>
            {#if (serverDiscovery?.servers.length ?? 0) > 0}
              <div class="flex flex-wrap gap-1.5">
                {#each serverDiscovery?.servers ?? [] as srv (`${srv.source}:${srv.port}:${srv.url}`)}
                  <button
                    type="button"
                    class="gp-btn font-mono text-micro!"
                    data-size="sm"
                    title="{srv.url} ({srv.source})"
                    onclick={() => openServerUrl(srv.url)}
                  >
                    <span>:{srv.port}</span>
                    <span class="text-textMuted truncate max-w-[160px]">{srv.hostname ?? srv.process ?? srv.label}</span>
                  </button>
                {/each}
              </div>
            {/if}
            {#if serverDiscovery?.run_script}
              <div class="flex items-center justify-between gap-2 pt-1.5 text-micro">
                <span class="flex items-center gap-1.5 font-mono text-textMuted min-w-0">
                  <FileCodeCorner size={11} class="shrink-0" />
                  <span class="truncate">{serverDiscovery.run_script.path}</span>
                  {#if serverDiscovery.run_script.preview_url}
                    <span class="gp-chip shrink-0" data-tone={serverDiscovery.run_script.preview_listening ? "ok" : "neutral"}>
                      {serverDiscovery.run_script.preview_listening ? "Listening" : "Not listening"}
                    </span>
                  {/if}
                </span>
                {#if serverDiscovery.run_script.preview_url}
                  {@const previewUrl = serverDiscovery.run_script.preview_url}
                  <button
                    type="button"
                    class="gp-btn font-mono text-micro! shrink-0"
                    data-size="sm"
                    onclick={() => openServerUrl(previewUrl)}
                  >
                    Open {previewUrl}
                  </button>
                {:else}
                  <span class="text-textMuted">Add <code># gitpulse-preview: http://localhost:PORT</code></span>
                {/if}
              </div>
            {/if}
          </div>
        {:else if !terminated}
          {#if discoveryError}
            <div class="gp-notice max-w-md text-micro" data-tone="danger" role="alert" data-testid="browser-server-discovery-error" style="overflow-wrap:anywhere">
              {discoveryError}
            </div>
          {/if}
          <button
            type="button"
            class="gp-btn text-micro!"
            data-size="sm"
            disabled={discoveringServers}
            onclick={() => refreshLocalServers()}
          >
            <RefreshCw size={11} class={discoveringServers ? "animate-spin" : ""} />
            <span>{discoveringServers ? "Scanning ports…" : discoveryError ? "Retry server detection" : "Detect local servers"}</span>
          </button>
        {/if}
      </div>
    {:else if picking && pickPreview}
      <BrowserElementPicker
        preview={pickPreview}
        busy={capturing || inspecting}
        snapshotVersion={pickSnapshotVersion}
        syncPending={pickSyncPending}
        sendTarget={lastPickTarget}
        onSelectTarget={(next) => (lastPickTarget = next)}
        allowTerminalTarget={Boolean(onSendToAgent)}
        {terminalAgentLabel}
        onInspectPoint={inspectPickPoint}
        onApplyEdits={applyPickEdits}
        onResetEdits={resetPickEdits}
        onConfirmSend={onSendToAgent ? confirmPickSend : undefined}
        onRefreshSnapshot={() => pickDriftRefresher.runManual()}
        onCancel={cancelPickElement}
      />
    {:else if onscreen && occluded}
      <div class="h-full flex items-center justify-center text-meta text-textMuted" data-testid="browser-session-covered">
        The page is hidden while a menu or dialog is open.
      </div>
    {/if}
  </div>
</div>
