<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import {
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowUpDown,
    Box,
    Check,
    ChevronLeft,
    ChevronRight,
    Copy,
    Image,
    Layers,
    LoaderCircle,
    Maximize2,
    Minimize2,
    Plus,
    RefreshCw,
    Search,
    Send,
    X,
  } from "@lucide/svelte";
  import type {
    BrowserElementNode,
    BrowserElementPick,
    BrowserElementRect,
    BrowserSnapshotPreview,
  } from "../browser/browserSession";
  import {
    computeBoxModelOverlays,
    computeContentBoxSize,
    computeDistanceGuides,
    computeFloatingPlacement,
    computeHudDockSide,
    cropSnapshotToElementBlob,
    formatComputedStylesCss,
    isSameElementNode,
    parsePickerTarget,
    pickDisplayLabel,
    rectToOverlayPercent,
    resolvePickerTarget,
    serializePickerTarget,
    type PickerCaptureMode,
    type PickerMaviThreadOption,
    type PickerSendTarget,
  } from "../browser/elementPicker";
  import { maviStore } from "../mavi/store.svelte";
  import { copyImageBlob, createCopyFlash } from "../desktop/clipboard";
  import { isMacOS } from "../platform";
  import { liquidSelection } from "../ui/transitions";
  import { crossfade } from "svelte/transition";

  type InspectorTab = "info" | "styles" | "box" | "html";

  const INSPECTOR_TABS: { id: InspectorTab; label: string }[] = [
    { id: "info", label: "Info" },
    { id: "styles", label: "Styles" },
    { id: "box", label: "Box" },
    { id: "html", label: "HTML" },
  ];

  /** The tab strip wears the header's glass pill on macOS, like every other tablist. */
  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());
  type CopyKind = "selector" | "styles" | "html" | "image";

  interface SurfacePoint {
    x: number;
    y: number;
    width: number;
    height: number;
  }

  let {
    preview,
    busy = false,
    snapshotVersion = 0,
    sendTarget,
    onSelectTarget,
    allowTerminalTarget = true,
    terminalAgentLabel = null,
    onInspectPoint,
    onConfirmSend,
    onRefreshSnapshot,
    onCancel,
  }: {
    preview: BrowserSnapshotPreview;
    busy?: boolean;
    snapshotVersion?: number;
    sendTarget?: PickerSendTarget;
    onSelectTarget?: (target: PickerSendTarget) => void;
    allowTerminalTarget?: boolean;
    terminalAgentLabel?: string | null;
    onInspectPoint: (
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
    ) => Promise<BrowserElementPick>;
    onConfirmSend?: (payload: {
      picks: BrowserElementPick[];
      captureMode: PickerCaptureMode;
      note: string;
      includeStyles: boolean;
      target: PickerSendTarget;
    }) => Promise<string | void> | string | void;
    onRefreshSnapshot?: () => Promise<void> | void;
    onCancel: () => void;
  } = $props();

  let surfaceEl = $state<HTMLDivElement | null>(null);

  let captureMode = $state<PickerCaptureMode>("crop");
  let showBoxModel = $state(true);
  let activeTab = $state<InspectorTab>("info");
  let note = $state("");
  let includeStyles = $state(false);
  let localTarget = $state<PickerSendTarget | null>(null);

  const maviThreadOptions = $derived.by((): PickerMaviThreadOption[] => {
    const focusedKey = maviStore.openKey;
    return maviStore.records
      .filter((record) => {
        if (record.target.kind !== "local" || record.movedToTerminalAt !== null) return false;
        const summary = maviStore.summaryOf(record);
        const active = summary !== null && summary.phase !== "ended";
        const shown = Boolean(maviStore.paneShowing(record.key));
        return active || shown;
      })
      .sort((a, b) => {
        if (a.key === focusedKey) return -1;
        if (b.key === focusedKey) return 1;
        return b.lastActivityAt - a.lastActivityAt;
      })
      .slice(0, 20)
      .map((record) => ({
        key: record.key,
        title: record.title || "Untitled thread",
      }));
  });

  const effectiveTarget = $derived(
    resolvePickerTarget({
      remembered: localTarget ?? sendTarget,
      maviThreads: maviThreadOptions,
      allowTerminal: allowTerminalTarget,
      hasLiveTerminalAgent: Boolean(terminalAgentLabel),
    }),
  );

  const targetSelectValue = $derived(serializePickerTarget(effectiveTarget));

  const sendButtonLabel = $derived.by(() => {
    const countSuffix = effectivePicks.length > 1 ? ` (${effectivePicks.length})` : "";
    if (effectiveTarget.kind === "mavi_thread") return `Stage in Mavi${countSuffix}`;
    if (effectiveTarget.kind === "mavi_new") return `New Mavi thread${countSuffix}`;
    return effectivePicks.length > 1 ? `Send ${effectivePicks.length} elements` : "Send to agent";
  });

  function handleTargetChange(event: Event) {
    const raw = (event.currentTarget as HTMLSelectElement).value;
    const next = parsePickerTarget(raw);
    localTarget = next;
    inspectError = null;
    onSelectTarget?.(next);
  }

  let hoverCursor = $state<{ xPct: number; yPct: number } | null>(null);
  let hoverPick = $state.raw<BrowserElementPick | null>(null);
  let hoverInspecting = $state(false);
  let hoverStackIndex = $state(0);
  let hoverAncestorDepth = $state(0);

  let lockedPick = $state.raw<BrowserElementPick | null>(null);
  let lockedPoint = $state<SurfacePoint | null>(null);
  let lockedStackIndex = $state(0);
  let lockedAncestorDepth = $state(0);
  let previewNode = $state.raw<BrowserElementNode | null>(null);
  let descendantTrail = $state.raw<BrowserElementNode[]>([]);
  let lockInspecting = $state(false);

  let hudDockOverride = $state<"top" | "bottom" | null>(null);
  let hudMinimized = $state(false);

  let searchOpen = $state(false);
  let searchQuery = $state("");
  let searchMatches = $state.raw<BrowserElementNode[]>([]);
  let searchMatchIndex = $state(0);
  let searchInputEl = $state<HTMLInputElement | null>(null);
  let searchInFlight = $state(false);
  let lastViewport = $state<{ width: number; height: number } | null>(null);

  let picks = $state.raw<BrowserElementPick[]>([]);
  let refreshing = $state(false);
  let sending = $state(false);
  let inspectError = $state<string | null>(null);
  let copiedKind = $state<CopyKind | null>(null);

  let disposed = false;
  let hoverSeq = 0;
  let lockSeq = 0;
  let searchSeq = 0;
  let hoverInFlight = false;
  let lastInspectTime = 0;
  let lastInspectCoords: { x: number; y: number } | null = null;
  let pendingHover: SurfacePoint | null = null;
  let hoverTimer: ReturnType<typeof setTimeout> | null = null;
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  let lastExecutedQuery = $state("");
  let lastSearchLocked = false;
  let lastSyncedSnapshotVersion = 0;

  const copyFlash = createCopyFlash((lit) => {
    if (!lit && !disposed) copiedKind = null;
  });

  const effectivePicks = $derived.by(() => {
    if (picks.length > 0) return picks;
    return lockedPick ? [lockedPick] : [];
  });

  const lockedInPicksIndex = $derived.by(() => {
    if (!lockedPick) return -1;
    return picks.findIndex((p) => isSameElementNode(p, lockedPick));
  });

  const statusText = $derived.by(() => {
    if (sending || busy) return "Sending…";
    if (refreshing) return "Refreshing…";
    if (picks.length > 0) return `${picks.length} selected`;
    if (lockedPick) return "Locked";
    return "Inspecting";
  });

  const autoHudDock = $derived.by((): "top" | "bottom" => {
    if (!lockedPick) return "bottom";
    return computeHudDockSide(lockedPick.rect, lockedPick.viewport_height);
  });

  const hudDock = $derived(hudDockOverride ?? autoHudDock);

  const contentBoxSize = $derived.by(() => {
    if (!lockedPick) return { width: 0, height: 0 };
    return computeContentBoxSize(lockedPick.rect, lockedPick.box_model);
  });

  const lockedDisplayRect = $derived.by((): BrowserElementRect | null => {
    if (previewNode) return previewNode.rect;
    return lockedPick ? lockedPick.rect : null;
  });

  const lockedBoxOverlay = $derived.by(() => {
    if (!lockedPick || !lockedDisplayRect) return null;
    const vw = lockedPick.viewport_width;
    const vh = lockedPick.viewport_height;
    if (previewNode) {
      return computeBoxModelOverlays(lockedDisplayRect, undefined, vw, vh);
    }
    return computeBoxModelOverlays(lockedDisplayRect, lockedPick.box_model, vw, vh);
  });

  const hoverBoxOverlay = $derived.by(() => {
    if (!hoverPick) return null;
    if (lockedPick && isSameElementNode(lockedPick, hoverPick)) return null;
    return computeBoxModelOverlays(
      hoverPick.rect,
      hoverPick.box_model,
      hoverPick.viewport_width,
      hoverPick.viewport_height,
    );
  });

  const distanceGuides = $derived.by(() => {
    if (!lockedPick || !hoverPick) return [];
    if (isSameElementNode(lockedPick, hoverPick)) return [];
    const vw = hoverPick.viewport_width || lockedPick.viewport_width;
    const vh = hoverPick.viewport_height || lockedPick.viewport_height;
    return computeDistanceGuides(lockedPick.rect, hoverPick.rect, vw, vh);
  });

  const floatingBadge = $derived.by(() => {
    if (!hoverPick) return null;
    if (lockedPick && isSameElementNode(lockedPick, hoverPick)) return null;
    const placement = computeFloatingPlacement(
      hoverPick.rect,
      hoverPick.viewport_width,
      hoverPick.viewport_height,
    );
    const tx = placement.alignX === "right" ? "-100%" : placement.alignX === "center" ? "-50%" : "0";
    const ty = placement.placeY === "above" ? "-100%" : "0";
    return {
      pick: hoverPick,
      placement,
      transform: `translate(${tx}, ${ty})`,
    };
  });

  const breadcrumbs = $derived.by(() => {
    if (!lockedPick) return [];
    const items: Array<{ node: BrowserElementNode; depth: number; active: boolean }> = [];
    const ancestors = lockedPick.ancestors ?? [];
    for (let i = ancestors.length - 1; i >= 0; i--) {
      items.push({
        node: ancestors[i],
        depth: lockedAncestorDepth + i + 1,
        active: false,
      });
    }
    items.push({
      node: toElementNode(lockedPick),
      depth: lockedAncestorDepth,
      active: true,
    });
    for (let i = descendantTrail.length - 1; i >= 0; i--) {
      items.push({
        node: descendantTrail[i],
        depth: lockedAncestorDepth - (descendantTrail.length - i),
        active: false,
      });
    }
    return items;
  });

  function toElementNode(pick: BrowserElementPick): BrowserElementNode {
    return {
      selector: pick.selector,
      short_selector: pick.short_selector ?? pickDisplayLabel(pick),
      tag: pick.tag,
      id: pick.id,
      classes: pick.classes,
      test_id: pick.test_id ?? "",
      role: pick.role ?? "",
      text: pick.text,
      rect: pick.rect,
      in_shadow_dom: pick.in_shadow_dom,
      shadow_host: pick.shadow_host,
      in_iframe: pick.in_iframe,
      frame_url: pick.frame_url,
      pointer_events_none: pick.pointer_events_none,
    };
  }

  function recordViewport(pick: BrowserElementPick) {
    if (pick.viewport_width > 0 && pick.viewport_height > 0) {
      lastViewport = { width: pick.viewport_width, height: pick.viewport_height };
    }
  }

  function currentViewportSize(): { width: number; height: number } {
    if (lastViewport) return lastViewport;
    if (lockedPick && lockedPick.viewport_width > 0 && lockedPick.viewport_height > 0) {
      return { width: lockedPick.viewport_width, height: lockedPick.viewport_height };
    }
    if (hoverPick && hoverPick.viewport_width > 0 && hoverPick.viewport_height > 0) {
      return { width: hoverPick.viewport_width, height: hoverPick.viewport_height };
    }
    if (surfaceEl) {
      const rect = surfaceEl.getBoundingClientRect();
      if (rect.width >= 1 && rect.height >= 1) {
        return { width: rect.width, height: rect.height };
      }
    }
    return { width: 800, height: 480 };
  }

  function surfacePointForNode(node: BrowserElementNode): SurfacePoint {
    const rect = surfaceEl?.getBoundingClientRect();
    const sW = rect && rect.width >= 1 ? rect.width : currentViewportSize().width;
    const sH = rect && rect.height >= 1 ? rect.height : currentViewportSize().height;
    const vp = currentViewportSize();
    const cx = node.rect.x + Math.max(0, node.rect.width) / 2;
    const cy = node.rect.y + Math.max(0, node.rect.height) / 2;
    const x = Math.min(sW, Math.max(0, (cx / vp.width) * sW));
    const y = Math.min(sH, Math.max(0, (cy / vp.height) * sH));
    return { x, y, width: sW, height: sH };
  }

  function clearHoverTimer() {
    if (hoverTimer !== null) {
      clearTimeout(hoverTimer);
      hoverTimer = null;
    }
  }

  function clearSearchTimer() {
    if (searchTimer !== null) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
  }

  function pointFromEvent(event: MouseEvent | PointerEvent): SurfacePoint | null {
    if (!surfaceEl) return null;
    const rect = surfaceEl.getBoundingClientRect();
    if (rect.width < 1 || rect.height < 1) return null;
    const x = Math.min(rect.width, Math.max(0, event.clientX - rect.left));
    const y = Math.min(rect.height, Math.max(0, event.clientY - rect.top));
    return { x, y, width: rect.width, height: rect.height };
  }

  function scheduleHoverInspect(pt: SurfacePoint) {
    if (
      lastInspectCoords &&
      Math.hypot(pt.x - lastInspectCoords.x, pt.y - lastInspectCoords.y) < 2
    ) {
      return;
    }
    pendingHover = pt;
    if (hoverInFlight) return;
    const elapsed = performance.now() - lastInspectTime;
    if (lastInspectTime === 0 || elapsed >= 45) {
      clearHoverTimer();
      void flushHoverInspect();
      return;
    }
    if (hoverTimer === null) {
      hoverTimer = setTimeout(() => {
        hoverTimer = null;
        void flushHoverInspect();
      }, Math.max(0, 45 - elapsed));
    }
  }

  async function flushHoverInspect() {
    if (disposed || hoverInFlight || !pendingHover) return;
    const pt = pendingHover;
    pendingHover = null;
    hoverInFlight = true;
    hoverInspecting = true;
    lastInspectTime = performance.now();
    lastInspectCoords = { x: pt.x, y: pt.y };
    const seq = ++hoverSeq;
    const stackIndex = lockedPick ? 0 : hoverStackIndex;
    const ancestorDepth = lockedPick ? 0 : hoverAncestorDepth;
    try {
      const picked = await onInspectPoint(pt.x, pt.y, pt.width, pt.height, {
        stackIndex,
        ancestorDepth,
      });
      if (!disposed && seq === hoverSeq) {
        recordViewport(picked);
        hoverPick = picked;
        inspectError = null;
      }
    } catch {
      if (!disposed && seq === hoverSeq) {
        hoverPick = null;
      }
    } finally {
      hoverInFlight = false;
      if (!disposed) {
        hoverInspecting = false;
        if (pendingHover && !refreshing && !sending && !busy) {
          const elapsed = performance.now() - lastInspectTime;
          if (elapsed >= 45) {
            void flushHoverInspect();
          } else if (hoverTimer === null) {
            hoverTimer = setTimeout(() => {
              hoverTimer = null;
              void flushHoverInspect();
            }, Math.max(0, 45 - elapsed));
          }
        }
      }
    }
  }

  function handleSurfacePointerMove(event: PointerEvent) {
    if (refreshing || sending || busy) return;
    const pt = pointFromEvent(event);
    if (!pt) return;
    hoverCursor = {
      xPct: (pt.x / pt.width) * 100,
      yPct: (pt.y / pt.height) * 100,
    };
    if (!lockedPick) {
      const movedEnough =
        !lastInspectCoords ||
        Math.hypot(pt.x - lastInspectCoords.x, pt.y - lastInspectCoords.y) >= 4;
      if (movedEnough) {
        hoverStackIndex = 0;
        hoverAncestorDepth = 0;
      }
    }
    scheduleHoverInspect(pt);
  }

  function handleSurfacePointerLeave() {
    hoverCursor = null;
    pendingHover = null;
    clearHoverTimer();
    if (!lockedPick) {
      hoverPick = null;
    }
  }

  async function inspectForLock(
    pt: SurfacePoint,
    stackIndex: number,
    ancestorDepth: number,
    extra?: { selector?: string; frameUrl?: string; shadowHost?: string },
  ): Promise<BrowserElementPick | null> {
    const seq = ++lockSeq;
    lockInspecting = true;
    inspectError = null;
    try {
      const picked = await onInspectPoint(pt.x, pt.y, pt.width, pt.height, {
        stackIndex,
        ancestorDepth,
        ...(extra?.selector ? { selector: extra.selector } : {}),
        ...(extra?.frameUrl ? { frameUrl: extra.frameUrl } : {}),
        ...(extra?.shadowHost ? { shadowHost: extra.shadowHost } : {}),
      });
      if (disposed || seq !== lockSeq) return null;
      recordViewport(picked);
      return picked;
    } catch {
      if (!disposed && seq === lockSeq) {
        inspectError = "Couldn't inspect that element.";
      }
      return null;
    } finally {
      if (!disposed && seq === lockSeq) {
        lockInspecting = false;
      }
    }
  }

  async function handleSurfaceClick(event: MouseEvent) {
    if (refreshing || sending || busy) return;
    const pt = pointFromEvent(event);
    if (!pt) return;

    const instantSend = (event.metaKey || event.ctrlKey) && Boolean(onConfirmSend);
    const shiftToggle = event.shiftKey;
    const initialStackIndex = lockedPick ? 0 : hoverStackIndex;
    const initialAncestorDepth = lockedPick ? 0 : hoverAncestorDepth;

    if (instantSend && onConfirmSend) {
      const picked = await inspectForLock(pt, initialStackIndex, initialAncestorDepth);
      if (!picked || disposed) return;
      await sendPicks([picked]);
      return;
    }

    const picked = await inspectForLock(pt, initialStackIndex, initialAncestorDepth);
    if (!picked || disposed) return;

    if (shiftToggle) {
      const prevLocked = lockedPick;
      const existingIdx = picks.findIndex((p) => isSameElementNode(p, picked));
      if (existingIdx >= 0) {
        picks = picks.filter((_, i) => i !== existingIdx);
      } else if (picks.length === 0 && prevLocked && !isSameElementNode(prevLocked, picked)) {
        picks = [prevLocked, picked];
      } else {
        picks = [...picks, picked];
      }
    }

    lockedPick = picked;
    lockedPoint = pt;
    lockedStackIndex = picked.stack_index ?? initialStackIndex;
    lockedAncestorDepth = picked.ancestor_depth ?? initialAncestorDepth;
    hoverStackIndex = 0;
    hoverAncestorDepth = 0;
    previewNode = null;
    descendantTrail = [];
    hoverPick = picked;
    hudMinimized = false;
  }

  function unlockSelection() {
    lockSeq++;
    lockedPick = null;
    lockedPoint = null;
    lockedStackIndex = 0;
    lockedAncestorDepth = 0;
    hoverStackIndex = 0;
    hoverAncestorDepth = 0;
    previewNode = null;
    descendantTrail = [];
    hudDockOverride = null;
    hudMinimized = false;
  }

  async function inspectNode(node: BrowserElementNode) {
    const pt = surfacePointForNode(node);
    const picked = await inspectForLock(pt, 0, 0, {
      selector: node.selector,
      frameUrl: node.frame_url || undefined,
      shadowHost: node.shadow_host || undefined,
    });
    if (!picked || disposed) return;
    lockedPick = picked;
    lockedPoint = pt;
    lockedStackIndex = picked.stack_index ?? 0;
    lockedAncestorDepth = picked.ancestor_depth ?? 0;
    previewNode = null;
    descendantTrail = [];
    hoverPick = picked;
    hudMinimized = false;
  }

  async function jumpToAncestorDepth(targetDepth: number, targetNode?: BrowserElementNode) {
    if (targetDepth < 0 || targetDepth > 32) return;
    if (lockedPick && lockedPoint) {
      if (targetDepth === lockedAncestorDepth) return;
      if (targetDepth > lockedAncestorDepth) {
        const stepDelta = targetDepth - lockedAncestorDepth;
        const ancestors = lockedPick.ancestors ?? [];
        const previewTarget = targetNode ?? ancestors[stepDelta - 1] ?? null;
        const newTrail = [
          ...descendantTrail,
          toElementNode(lockedPick),
          ...ancestors.slice(0, Math.max(0, stepDelta - 1)),
        ];
        descendantTrail = newTrail;
        previewNode = previewTarget;
      } else {
        const downSteps = lockedAncestorDepth - targetDepth;
        const idx = descendantTrail.length - downSteps;
        previewNode = targetNode ?? (idx >= 0 ? descendantTrail[idx] : null);
        descendantTrail = idx > 0 ? descendantTrail.slice(0, idx) : [];
      }
      lockedAncestorDepth = targetDepth;
      const picked = await inspectForLock(lockedPoint, lockedStackIndex, targetDepth);
      if (picked && !disposed) {
        lockedPick = picked;
        lockedStackIndex = picked.stack_index ?? lockedStackIndex;
        lockedAncestorDepth = picked.ancestor_depth ?? targetDepth;
        previewNode = null;
      }
      return;
    }

    if (!lockedPick && hoverPick && lastInspectCoords && surfaceEl) {
      const rect = surfaceEl.getBoundingClientRect();
      if (rect.width < 1 || rect.height < 1) return;
      hoverAncestorDepth = targetDepth;
      const seq = ++hoverSeq;
      try {
        const picked = await onInspectPoint(
          lastInspectCoords.x,
          lastInspectCoords.y,
          rect.width,
          rect.height,
          { stackIndex: hoverStackIndex, ancestorDepth: targetDepth },
        );
        if (!disposed && seq === hoverSeq) {
          recordViewport(picked);
          hoverPick = picked;
        }
      } catch {
        /* ignore hover step error */
      }
    }
  }

  async function stepAncestor(delta: 1 | -1) {
    if (lockedPick) {
      if (delta > 0) {
        if ((lockedPick.ancestors?.length ?? 0) === 0 && lockedAncestorDepth >= 32) return;
        const nextNode = lockedPick.ancestors?.[0];
        if (!nextNode) return;
        await jumpToAncestorDepth(lockedAncestorDepth + 1, nextNode);
      } else if (lockedAncestorDepth > 0) {
        await jumpToAncestorDepth(lockedAncestorDepth - 1);
      } else if ((lockedPick.children?.length ?? 0) > 0) {
        await inspectNode(lockedPick.children![0]);
      }
      return;
    }

    if (hoverPick) {
      if (delta > 0) {
        if ((hoverPick.ancestors?.length ?? 0) === 0) return;
        await jumpToAncestorDepth(hoverAncestorDepth + 1);
      } else if (hoverAncestorDepth > 0) {
        await jumpToAncestorDepth(hoverAncestorDepth - 1);
      }
    }
  }

  async function stepSibling(delta: 1 | -1) {
    if (!lockedPick) return;
    const sibling = delta < 0 ? lockedPick.prev_sibling : lockedPick.next_sibling;
    if (!sibling) return;
    await inspectNode(sibling);
  }

  async function cycleStackLayer(delta: 1 | -1) {
    if (lockedPick && lockedPoint) {
      const stack = lockedPick.stack ?? [];
      if (stack.length <= 1) return;
      const current = lockedPick.stack_index ?? lockedStackIndex;
      const next = (current + delta + stack.length) % stack.length;
      lockedStackIndex = next;
      lockedAncestorDepth = 0;
      descendantTrail = [];
      previewNode = stack[next] ?? null;
      const picked = await inspectForLock(lockedPoint, next, 0);
      if (picked && !disposed) {
        lockedPick = picked;
        lockedStackIndex = picked.stack_index ?? next;
        lockedAncestorDepth = picked.ancestor_depth ?? 0;
        previewNode = null;
      }
      return;
    }

    if (!lockedPick && hoverPick && lastInspectCoords && surfaceEl) {
      const stack = hoverPick.stack ?? [];
      if (stack.length <= 1) return;
      const rect = surfaceEl.getBoundingClientRect();
      if (rect.width < 1 || rect.height < 1) return;
      const current = hoverPick.stack_index ?? hoverStackIndex;
      const next = (current + delta + stack.length) % stack.length;
      hoverStackIndex = next;
      hoverAncestorDepth = 0;
      const seq = ++hoverSeq;
      try {
        const picked = await onInspectPoint(
          lastInspectCoords.x,
          lastInspectCoords.y,
          rect.width,
          rect.height,
          { stackIndex: next, ancestorDepth: 0 },
        );
        if (!disposed && seq === hoverSeq) {
          recordViewport(picked);
          hoverPick = picked;
        }
      } catch {
        /* ignore hover layer error */
      }
    }
  }

  async function openSearch() {
    searchOpen = true;
    await tick();
    searchInputEl?.focus();
    searchInputEl?.select();
  }

  function closeSearch() {
    clearSearchTimer();
    searchSeq++;
    searchOpen = false;
    searchInFlight = false;
    searchMatches = [];
    searchMatchIndex = 0;
    lastExecutedQuery = "";
    lastSearchLocked = false;
    searchInputEl?.blur();
  }

  async function runSearch(query: string, matchIdx: number, lockMatch: boolean) {
    const trimmed = query.trim();
    if (!trimmed) {
      searchMatches = [];
      searchMatchIndex = 0;
      lastExecutedQuery = "";
      lastSearchLocked = false;
      return;
    }
    clearSearchTimer();
    const seq = ++searchSeq;
    searchInFlight = true;
    inspectError = null;
    const vp = currentViewportSize();
    try {
      const picked = await onInspectPoint(0, 0, vp.width, vp.height, {
        query: trimmed,
        stackIndex: matchIdx,
      });
      if (disposed || seq !== searchSeq) return;
      recordViewport(picked);
      const matches = picked.matches ?? [];
      searchMatches = matches;
      lastExecutedQuery = trimmed;
      if (matches.length > 0) {
        const clampedIdx = ((matchIdx % matches.length) + matches.length) % matches.length;
        searchMatchIndex = clampedIdx;
        if (lockMatch) {
          const activeNode = matches[clampedIdx] ?? toElementNode(picked);
          lockedPick = picked;
          lockedPoint = surfacePointForNode(activeNode);
          lockedStackIndex = picked.stack_index ?? 0;
          lockedAncestorDepth = picked.ancestor_depth ?? 0;
          previewNode = null;
          descendantTrail = [];
          hoverPick = picked;
          hudMinimized = false;
          lastSearchLocked = true;
        }
      } else {
        searchMatchIndex = 0;
        lastSearchLocked = false;
      }
    } catch {
      if (!disposed && seq === searchSeq) {
        inspectError = "Couldn't search elements.";
      }
    } finally {
      if (!disposed && seq === searchSeq) {
        searchInFlight = false;
      }
    }
  }

  function handleSearchInput() {
    clearSearchTimer();
    const trimmed = searchQuery.trim();
    if (!trimmed) {
      searchMatches = [];
      searchMatchIndex = 0;
      lastExecutedQuery = "";
      lastSearchLocked = false;
      return;
    }
    searchTimer = setTimeout(() => {
      searchTimer = null;
      void runSearch(searchQuery, 0, false);
    }, 160);
  }

  async function handleSearchEnter(shiftKey: boolean) {
    clearSearchTimer();
    const trimmed = searchQuery.trim();
    if (!trimmed) return;
    if (trimmed !== lastExecutedQuery || searchMatches.length === 0) {
      await runSearch(trimmed, 0, true);
      return;
    }
    if (!lastSearchLocked) {
      await runSearch(trimmed, searchMatchIndex, true);
      return;
    }
    const delta = shiftKey ? -1 : 1;
    const next = (searchMatchIndex + delta + searchMatches.length) % searchMatches.length;
    await runSearch(trimmed, next, true);
  }

  async function stepSearchMatch(delta: 1 | -1) {
    const trimmed = lastExecutedQuery || searchQuery.trim();
    if (!trimmed || searchMatches.length === 0) return;
    const next = (searchMatchIndex + delta + searchMatches.length) % searchMatches.length;
    await runSearch(trimmed, next, true);
  }

  function handleSurfaceWheel(event: WheelEvent) {
    if (!event.altKey) return;
    if (!lockedPick && !hoverPick) return;
    event.preventDefault();
    if (event.deltaY < 0) {
      void stepAncestor(1);
    } else if (event.deltaY > 0) {
      void stepAncestor(-1);
    }
  }

  function toggleLockedInPicks() {
    if (!lockedPick) return;
    const existingIdx = lockedInPicksIndex;
    if (existingIdx >= 0) {
      removePick(existingIdx);
    } else {
      picks = [...picks, lockedPick];
    }
  }

  function removePick(index: number) {
    picks = picks.filter((_, i) => i !== index);
  }

  async function sendPicks(targets: BrowserElementPick[]) {
    if (!onConfirmSend || targets.length === 0 || sending || busy) return;
    sending = true;
    inspectError = null;
    try {
      const target = effectiveTarget;
      localTarget = target;
      onSelectTarget?.(target);
      const err = await onConfirmSend({
        picks: targets,
        captureMode,
        note,
        includeStyles,
        target,
      });
      if (!disposed && typeof err === "string" && err) {
        inspectError = err;
      }
    } catch (cause) {
      if (!disposed) {
        inspectError = cause instanceof Error ? cause.message : "Couldn't send selection.";
      }
    } finally {
      if (!disposed) sending = false;
    }
  }

  async function confirmSend() {
    await sendPicks(effectivePicks);
  }

  async function resyncLockedPick() {
    if (!lockedPick || disposed) return;
    const target = lockedPick;
    const pt = lockedPoint ?? surfacePointForNode(toElementNode(target));
    const picked = await inspectForLock(pt, lockedStackIndex, lockedAncestorDepth, {
      selector: target.selector,
      frameUrl: target.frame_url || undefined,
      shadowHost: target.shadow_host || undefined,
    });
    if (picked && !disposed) {
      lockedPick = picked;
      lockedPoint = surfacePointForNode(toElementNode(picked));
      lockedStackIndex = picked.stack_index ?? lockedStackIndex;
      lockedAncestorDepth = picked.ancestor_depth ?? lockedAncestorDepth;
      previewNode = null;
      hoverPick = picked;
    }
  }

  $effect(() => {
    const version = snapshotVersion;
    if (version !== lastSyncedSnapshotVersion) {
      lastSyncedSnapshotVersion = version;
      if (lockedPick) {
        void resyncLockedPick();
      }
    }
  });

  async function handleRefreshSnapshot() {
    if (!onRefreshSnapshot || refreshing || sending || busy) return;
    const versionBefore = snapshotVersion;
    refreshing = true;
    inspectError = null;
    try {
      await onRefreshSnapshot();
      if (!disposed && lockedPick && snapshotVersion === versionBefore) {
        await resyncLockedPick();
      }
    } finally {
      if (!disposed) refreshing = false;
    }
  }

  async function copySelector() {
    const target = lockedPick ?? hoverPick;
    if (!target?.selector) return;
    copiedKind = "selector";
    if (!(await copyFlash.copy(target.selector))) {
      if (!disposed) copiedKind = null;
    }
  }

  async function copyStyles() {
    if (!lockedPick) return;
    const css = formatComputedStylesCss(lockedPick);
    if (!css) return;
    copiedKind = "styles";
    if (!(await copyFlash.copy(css))) {
      if (!disposed) copiedKind = null;
    }
  }

  async function copyHtml() {
    if (!lockedPick) return;
    const snippet = lockedPick.html_snippet || `<${lockedPick.tag}>`;
    copiedKind = "html";
    if (!(await copyFlash.copy(snippet))) {
      if (!disposed) copiedKind = null;
    }
  }

  async function copyElementImage() {
    if (!lockedPick) return;
    const target = lockedPick;
    copiedKind = "image";
    const ok = await copyImageBlob(
      cropSnapshotToElementBlob(preview.data_url, target).then((blob) => {
        if (!blob) throw new Error("crop unavailable");
        return blob;
      }),
    );
    if (ok) {
      copyFlash.flash();
    } else if (!disposed) {
      copiedKind = null;
    }
  }

  function stopBubble(event: Event) {
    event.stopPropagation();
  }

  function handleWindowKeyDown(event: KeyboardEvent) {
    const target = event.target as HTMLElement | null;
    const inSearch = Boolean(searchInputEl && target === searchInputEl);
    const inInput = Boolean(
      target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable),
    );

    if (inSearch) {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        closeSearch();
        return;
      }
      if (event.key === "Enter") {
        event.preventDefault();
        event.stopPropagation();
        void handleSearchEnter(event.shiftKey);
        return;
      }
      return;
    }

    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      if (inInput) target?.blur();
      if (searchOpen) {
        closeSearch();
      } else if (lockedPick) {
        unlockSelection();
      } else {
        onCancel();
      }
      return;
    }

    if (event.key === "Enter") {
      if (target?.tagName === "SELECT") return;
      if (!inInput && target?.tagName === "BUTTON") return;
      if ((lockedPick || picks.length > 0) && onConfirmSend) {
        event.preventDefault();
        event.stopPropagation();
        void confirmSend();
      }
      return;
    }

    if (inInput) return;

    if (event.key === "/" && !event.metaKey && !event.ctrlKey && !event.altKey) {
      event.preventDefault();
      event.stopPropagation();
      void openSearch();
      return;
    }

    if (event.key === "ArrowLeft") {
      if (lockedPick?.prev_sibling) {
        event.preventDefault();
        event.stopPropagation();
        void stepSibling(-1);
      }
      return;
    }

    if (event.key === "ArrowRight") {
      if (lockedPick?.next_sibling) {
        event.preventDefault();
        event.stopPropagation();
        void stepSibling(1);
      }
      return;
    }

    if (event.key === "ArrowUp" || event.key === "[") {
      if (lockedPick || hoverPick) {
        event.preventDefault();
        event.stopPropagation();
        void stepAncestor(1);
      }
      return;
    }

    if (event.key === "ArrowDown" || event.key === "]") {
      if (lockedPick || hoverPick) {
        event.preventDefault();
        event.stopPropagation();
        void stepAncestor(-1);
      }
      return;
    }

    if (event.key === "Tab") {
      const stackLen = lockedPick
        ? (lockedPick.stack?.length ?? 0)
        : (hoverPick?.stack?.length ?? 0);
      if (stackLen > 1) {
        event.preventDefault();
        event.stopPropagation();
        void cycleStackLayer(event.shiftKey ? -1 : 1);
      }
      return;
    }

    if (event.metaKey || event.ctrlKey || event.altKey) return;

    const lower = event.key.toLowerCase();
    if (lower === "c" && (lockedPick || hoverPick)) {
      event.preventDefault();
      event.stopPropagation();
      void copySelector();
    } else if (lower === "b") {
      event.preventDefault();
      event.stopPropagation();
      showBoxModel = !showBoxModel;
    } else if (lower === "r" && onRefreshSnapshot) {
      event.preventDefault();
      event.stopPropagation();
      void handleRefreshSnapshot();
    }
  }

  onMount(() => {
    window.addEventListener("keydown", handleWindowKeyDown, true);
    return () => {
      window.removeEventListener("keydown", handleWindowKeyDown, true);
    };
  });

  onDestroy(() => {
    disposed = true;
    clearHoverTimer();
    clearSearchTimer();
    copyFlash.dispose();
  });

  const boxModelSides = $derived.by(() => {
    const bm = lockedPick?.box_model;
    return {
      margin: bm?.margin ?? { top: 0, right: 0, bottom: 0, left: 0 },
      border: bm?.border ?? { top: 0, right: 0, bottom: 0, left: 0 },
      padding: bm?.padding ?? { top: 0, right: 0, bottom: 0, left: 0 },
    };
  });

  function fmtSide(n: number): string {
    return Number.isFinite(n) ? String(Math.round(n * 10) / 10) : "0";
  }

  const styleRows = $derived.by(() => {
    const s = lockedPick?.styles;
    if (!s) return [];
    return [
      { group: "Typography", label: "Font", value: s.font_family },
      { group: "Typography", label: "Size", value: s.font_size },
      { group: "Typography", label: "Weight", value: s.font_weight },
      { group: "Typography", label: "Line height", value: s.line_height },
      { group: "Layout", label: "Display", value: s.display },
      { group: "Layout", label: "Position", value: s.position },
      { group: "Layout", label: "Flex direction", value: s.flex_direction },
      { group: "Layout", label: "Gap", value: s.gap },
      { group: "Layout", label: "Justify", value: s.justify_content },
      { group: "Layout", label: "Align", value: s.align_items },
      { group: "Layout", label: "Grid columns", value: s.grid_template_columns },
      { group: "Box", label: "Border radius", value: s.border_radius },
      { group: "Box", label: "Border", value: s.border },
      { group: "Box", label: "Overflow", value: s.overflow },
      { group: "Box", label: "Z-index", value: s.z_index },
      { group: "Box", label: "Opacity", value: s.opacity },
    ].filter((row) => row.value && row.value !== "none" && row.value !== "normal");
  });
</script>

<!-- Justified: a pointer-only picking canvas over a screenshot of the remote page;
     the keyboard path is the search field, the parent/child/sibling buttons and Escape. -->
<!-- svelte-ignore a11y_click_events_have_key_events -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  bind:this={surfaceEl}
  class="relative h-full w-full select-none overflow-hidden bg-background cursor-crosshair"
  data-testid="browser-pick-overlay"
  onpointermove={handleSurfacePointerMove}
  onpointerleave={handleSurfacePointerLeave}
  onclick={(e) => void handleSurfaceClick(e)}
  onwheel={handleSurfaceWheel}
>
  <img
    src={preview.data_url}
    alt="Browser viewport for element inspection"
    class="block h-full w-full object-fill pointer-events-none"
    draggable="false"
  />

  <!-- Crosshair lines while hovering -->
  {#if hoverCursor}
    <div
      class="pointer-events-none absolute inset-y-0 w-px bg-accent/45"
      style="left:{hoverCursor.xPct}%"
    ></div>
    <div
      class="pointer-events-none absolute inset-x-0 h-px bg-accent/45"
      style="top:{hoverCursor.yPct}%"
    ></div>
  {/if}

  <!-- Multi-pick overlays -->
  {#each picks as item, idx (`${item.selector}:${idx}`)}
    {@const box = rectToOverlayPercent(item.rect, item.viewport_width, item.viewport_height)}
    {#if box}
      <div
        class="pointer-events-none absolute border border-ok bg-ok/15"
        style="left:{box.left}%;top:{box.top}%;width:{box.width}%;height:{box.height}%"
        data-testid="browser-pick-multipick-box"
      >
        <span class="inline-flex items-center justify-center rounded-full bg-ok px-1.5 py-0.5 font-mono text-micro font-semibold text-onOk tabular-nums">
          {idx + 1}
        </span>
      </div>
    {/if}
  {/each}

  <!-- Search match outlines -->
  {#if searchOpen && searchMatches.length > 0}
    {@const vp = currentViewportSize()}
    {#each searchMatches as match, idx (`${match.selector}:${idx}`)}
      {@const box = rectToOverlayPercent(match.rect, vp.width, vp.height)}
      {#if box}
        <div
          class="pointer-events-none absolute border {idx === searchMatchIndex ? 'border-info/90 bg-info/15' : 'border-info/65 bg-info/10'}"
          style="left:{box.left}%;top:{box.top}%;width:{box.width}%;height:{box.height}%"
          data-testid="browser-pick-search-match"
        ></div>
      {/if}
    {/each}
  {/if}

  <!-- Hover target overlay (or secondary hover while locked) -->
  {#if hoverBoxOverlay}
    {#if showBoxModel && !lockedPick}
      <div
        class="pointer-events-none absolute bg-warn/15 border border-warn/65"
        style="left:{hoverBoxOverlay.margin.left}%;top:{hoverBoxOverlay.margin.top}%;width:{hoverBoxOverlay.margin.width}%;height:{hoverBoxOverlay.margin.height}%"
      ></div>
      <div
        class="pointer-events-none absolute border border-accent bg-accent/15"
        style="left:{hoverBoxOverlay.border.left}%;top:{hoverBoxOverlay.border.top}%;width:{hoverBoxOverlay.border.width}%;height:{hoverBoxOverlay.border.height}%"
        data-testid="browser-pick-highlight"
      ></div>
      <div
        class="pointer-events-none absolute bg-ok/15"
        style="left:{hoverBoxOverlay.padding.left}%;top:{hoverBoxOverlay.padding.top}%;width:{hoverBoxOverlay.padding.width}%;height:{hoverBoxOverlay.padding.height}%"
      ></div>
      <div
        class="pointer-events-none absolute bg-accent/15"
        style="left:{hoverBoxOverlay.content.left}%;top:{hoverBoxOverlay.content.top}%;width:{hoverBoxOverlay.content.width}%;height:{hoverBoxOverlay.content.height}%"
      ></div>
    {:else}
      <div
        class="pointer-events-none absolute border border-accent bg-accent/15"
        style="left:{hoverBoxOverlay.border.left}%;top:{hoverBoxOverlay.border.top}%;width:{hoverBoxOverlay.border.width}%;height:{hoverBoxOverlay.border.height}%"
        data-testid={lockedPick ? "browser-pick-hover-highlight" : "browser-pick-highlight"}
      ></div>
    {/if}
  {/if}

  <!-- Locked target overlay -->
  {#if lockedBoxOverlay}
    {#if showBoxModel}
      <div
        class="pointer-events-none absolute bg-warn/15 border border-warn/65"
        style="left:{lockedBoxOverlay.margin.left}%;top:{lockedBoxOverlay.margin.top}%;width:{lockedBoxOverlay.margin.width}%;height:{lockedBoxOverlay.margin.height}%"
      ></div>
      <div
        class="pointer-events-none absolute border-2 border-accent bg-accent/15"
        style="left:{lockedBoxOverlay.border.left}%;top:{lockedBoxOverlay.border.top}%;width:{lockedBoxOverlay.border.width}%;height:{lockedBoxOverlay.border.height}%"
        data-testid="browser-pick-highlight"
      ></div>
      <div
        class="pointer-events-none absolute bg-ok/15"
        style="left:{lockedBoxOverlay.padding.left}%;top:{lockedBoxOverlay.padding.top}%;width:{lockedBoxOverlay.padding.width}%;height:{lockedBoxOverlay.padding.height}%"
      ></div>
      <div
        class="pointer-events-none absolute bg-accent/15"
        style="left:{lockedBoxOverlay.content.left}%;top:{lockedBoxOverlay.content.top}%;width:{lockedBoxOverlay.content.width}%;height:{lockedBoxOverlay.content.height}%"
      ></div>
    {:else}
      <div
        class="pointer-events-none absolute border-2 border-accent bg-accent/15"
        style="left:{lockedBoxOverlay.border.left}%;top:{lockedBoxOverlay.border.top}%;width:{lockedBoxOverlay.border.width}%;height:{lockedBoxOverlay.border.height}%"
        data-testid="browser-pick-highlight"
      ></div>
    {/if}
  {/if}

  <!-- Distance measurement guides between locked and hovered element -->
  {#each distanceGuides as guide, idx (`${guide.orientation}:${idx}`)}
    {#if guide.orientation === "horizontal"}
      <div
        class="pointer-events-none absolute h-px bg-danger flex items-center justify-center"
        style="left:{guide.xPct}%;top:{guide.yPct}%;width:{guide.lengthPct}%"
        data-testid="browser-pick-distance-guide"
      >
        <span class="rounded-sm bg-danger px-1 font-mono text-micro font-medium text-onDanger tabular-nums">
          {guide.label}
        </span>
      </div>
    {:else}
      <div
        class="pointer-events-none absolute w-px bg-danger flex items-center justify-center"
        style="left:{guide.xPct}%;top:{guide.yPct}%;height:{guide.lengthPct}%"
        data-testid="browser-pick-distance-guide"
      >
        <span class="rounded-sm bg-danger px-1 font-mono text-micro font-medium text-onDanger tabular-nums">
          {guide.label}
        </span>
      </div>
    {/if}
  {/each}

  <!-- Floating element badge while hovering -->
  {#if floatingBadge}
    <div
      class="pointer-events-none absolute flex items-center gap-1.5 rounded-full border border-edgeStrong bg-surface px-2.5 py-1 text-micro text-textPrimary shadow-pop max-w-[360px]"
      style="left:{floatingBadge.placement.leftPct}%;top:{floatingBadge.placement.topPct}%;transform:{floatingBadge.transform}"
      data-testid="browser-pick-floating-badge"
    >
      <span class="font-mono font-medium text-accent truncate">{pickDisplayLabel(floatingBadge.pick)}</span>
      <span class="text-textMuted tabular-nums shrink-0">
        {Math.round(floatingBadge.pick.rect.width)} × {Math.round(floatingBadge.pick.rect.height)}
      </span>
      {#if floatingBadge.pick.test_id}
        <span class="gp-chip shrink-0" data-size="inline" data-tone="ok">{floatingBadge.pick.test_id}</span>
      {/if}
      {#if floatingBadge.pick.pointer_events_none}
        <span class="gp-chip shrink-0" data-size="inline" data-tone="warn">no-pointer</span>
      {/if}
      {#if floatingBadge.pick.in_shadow_dom}
        <span class="gp-chip shrink-0" data-size="inline" data-tone="warn">shadow</span>
      {/if}
      {#if floatingBadge.pick.in_iframe}
        <span class="gp-chip shrink-0" data-size="inline" data-tone="info">iframe</span>
      {/if}
      {#if (floatingBadge.pick.stack?.length ?? 0) > 1}
        <span class="gp-chip shrink-0" data-size="inline" data-tone="accent">
          layer {(floatingBadge.pick.stack_index ?? 0) + 1}/{floatingBadge.pick.stack!.length}
        </span>
      {/if}
    </div>
  {/if}

  <!-- Floating top toolbar -->
  <div
    class="absolute top-2.5 left-1/2 -translate-x-1/2 flex items-center gap-1.5 rounded-full border border-edgeStrong bg-surface px-2.5 py-1 shadow-pop cursor-default max-w-[calc(100%-20px)]"
    data-testid="browser-pick-toolbar"
    onpointerenter={() => {
      hoverCursor = null;
    }}
    onpointermove={stopBubble}
    onpointerdown={stopBubble}
    onclick={stopBubble}
  >
    <span class="flex items-center gap-1 text-micro font-medium text-textPrimary px-1 shrink-0" data-testid="browser-pick-status">
      {#if hoverInspecting || lockInspecting || refreshing || sending || busy}
        <LoaderCircle size={11} class="animate-spin text-accent" />
      {/if}
      <span>{statusText}</span>
    </span>

    {#if onConfirmSend}
      <div class="gp-segmented shrink-0" data-size="sm" role="group" aria-label="Capture mode">
        <button
          type="button"
          class="gp-seg-btn"
          data-active={captureMode === "crop"}
          aria-pressed={captureMode === "crop"}
          data-testid="browser-pick-mode-crop"
          onclick={() => (captureMode = "crop")}
        >
          Crop
        </button>
        <button
          type="button"
          class="gp-seg-btn"
          data-active={captureMode === "annotated"}
          aria-pressed={captureMode === "annotated"}
          data-testid="browser-pick-mode-annotated"
          onclick={() => (captureMode = "annotated")}
        >
          Full + box
        </button>
        <button
          type="button"
          class="gp-seg-btn"
          data-active={captureMode === "none"}
          aria-pressed={captureMode === "none"}
          data-testid="browser-pick-mode-none"
          onclick={() => (captureMode = "none")}
        >
          No image
        </button>
      </div>
    {/if}

    <button
      type="button"
      class="gp-btn shrink-0 {searchOpen ? 'border-accent/65 text-accent' : ''}"
      data-size="sm"
      aria-pressed={searchOpen}
      title="Search elements (/)"
      data-testid="browser-pick-search-toggle"
      onclick={() => (searchOpen ? closeSearch() : void openSearch())}
    >
      <Search size={11} />
      <span class="gp-keycap">/</span>
    </button>

    <button
      type="button"
      class="gp-btn shrink-0 {showBoxModel ? 'border-accent/65 text-accent' : ''}"
      data-size="sm"
      aria-pressed={showBoxModel}
      title="Toggle box model overlay (B)"
      data-testid="browser-pick-toggle-box"
      onclick={() => (showBoxModel = !showBoxModel)}
    >
      <Box size={11} />
      <span class="gp-keycap">B</span>
    </button>

    {#if onRefreshSnapshot}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        title="Refresh snapshot (R)"
        data-testid="browser-pick-refresh"
        disabled={refreshing || sending || busy}
        onclick={() => void handleRefreshSnapshot()}
      >
        <RefreshCw size={11} class={refreshing ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    {/if}

    <button
      type="button"
      class="gp-btn shrink-0"
      data-size="sm"
      title="Cancel element picker (Esc)"
      data-testid="browser-pick-cancel"
      onclick={onCancel}
    >
      <X size={11} />
      <span class="gp-keycap">Esc</span>
    </button>
  </div>

  <!-- Search / Selector query bar -->
  {#if searchOpen}
    <div
      class="absolute top-12 left-1/2 -translate-x-1/2 w-[min(520px,calc(100%-20px))] flex items-center gap-1.5 rounded-full border border-edgeStrong bg-surface px-2.5 py-1 shadow-pop cursor-default"
      data-testid="browser-pick-search"
      onpointerenter={() => {
        hoverCursor = null;
      }}
      onpointermove={stopBubble}
      onpointerdown={stopBubble}
      onclick={stopBubble}
      onwheel={stopBubble}
    >
      {#if searchInFlight}
        <LoaderCircle size={12} class="animate-spin text-accent shrink-0" />
      {:else}
        <Search size={12} class="text-textMuted shrink-0" />
      {/if}
      <input
        bind:this={searchInputEl}
        bind:value={searchQuery}
        type="text"
        placeholder="Selector, @role, or text…"
        aria-label="Search elements"
        data-testid="browser-pick-search-input"
        class="flex-1 min-w-0 bg-transparent text-meta font-mono text-textPrimary outline-none placeholder:text-textMuted"
        oninput={handleSearchInput}
      />
      {#if lastExecutedQuery}
        <span class="font-mono text-micro text-textMuted tabular-nums shrink-0" data-testid="browser-pick-search-count">
          {searchMatches.length > 0 ? `${searchMatchIndex + 1}/${searchMatches.length}` : "0/0"}
        </span>
      {/if}
      <div class="flex items-center gap-0.5 shrink-0">
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Previous match"
          title="Previous match (Shift+Enter)"
          data-testid="browser-pick-search-prev"
          disabled={searchMatches.length <= 1}
          onclick={() => void stepSearchMatch(-1)}
        >
          <ChevronLeft size={12} />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Next match"
          title="Next match (Enter)"
          data-testid="browser-pick-search-next"
          disabled={searchMatches.length <= 1}
          onclick={() => void stepSearchMatch(1)}
        >
          <ChevronRight size={12} />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Close search"
          title="Close search (Esc)"
          data-testid="browser-pick-search-close"
          onclick={closeSearch}
        >
          <X size={12} />
        </button>
      </div>
    </div>
  {/if}

  <!-- Click-to-Lock Inspector HUD -->
  {#if lockedPick}
    <div
      class="absolute {hudDock === 'top' ? (searchOpen ? 'top-24' : 'top-12') : 'bottom-2.5'} left-1/2 -translate-x-1/2 w-[min(760px,calc(100%-20px))] max-h-[60%] flex flex-col gap-2 gp-card p-2.5 shadow-float cursor-default overflow-hidden"
      data-testid="browser-pick-hud"
      data-dock={hudDock}
      onpointerenter={() => {
        hoverCursor = null;
      }}
      onpointermove={stopBubble}
      onpointerdown={stopBubble}
      onclick={stopBubble}
      onwheel={stopBubble}
    >
      <!-- Header row -->
      <div class="flex items-center justify-between gap-2 min-w-0">
        <div class="flex items-center gap-1.5 min-w-0 flex-1 flex-wrap">
          <span class="font-mono text-xs font-medium text-accent truncate" title={lockedPick.selector}>
            {pickDisplayLabel(lockedPick)}
          </span>
          <span class="gp-chip shrink-0 tabular-nums" data-size="inline" data-tone="neutral">
            {Math.round(lockedPick.rect.width)} × {Math.round(lockedPick.rect.height)}
          </span>
          {#if lockedPick.test_id}
            <span class="gp-chip shrink-0" data-size="inline" data-tone="ok">{lockedPick.test_id}</span>
          {/if}
          {#if lockedPick.role}
            <span class="gp-chip shrink-0" data-size="inline" data-tone="info">{lockedPick.role}</span>
          {/if}
          {#if lockedPick.pointer_events_none}
            <span class="gp-chip shrink-0" data-size="inline" data-tone="warn" data-testid="browser-pick-no-pointer">no-pointer</span>
          {/if}
          {#if lockedPick.in_shadow_dom}
            <span class="gp-chip shrink-0" data-size="inline" data-tone="warn">shadow</span>
          {/if}
          {#if lockedPick.in_iframe}
            <span class="gp-chip shrink-0" data-size="inline" data-tone="info">iframe</span>
          {/if}
          {#if lockedPick.interactive_ancestor}
            <button
              type="button"
              class="gp-chip cursor-pointer shrink-0"
              data-size="inline"
              data-tone="accent"
              title="Select interactive ancestor ({lockedPick.interactive_ancestor.selector})"
              data-testid="browser-pick-interactive-ancestor"
              onclick={() => lockedPick?.interactive_ancestor && void inspectNode(lockedPick.interactive_ancestor)}
            >
              Select {pickDisplayLabel(lockedPick.interactive_ancestor)}
            </button>
          {/if}
        </div>

        <div class="flex items-center gap-1 shrink-0">
          {#if (lockedPick.stack?.length ?? 0) > 1}
            <div class="flex items-center gap-0.5 rounded-full border border-edge bg-background/70 px-1">
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label="Previous layer"
                title="Previous overlapping layer (Shift+Tab)"
                data-testid="browser-pick-layer-prev"
                onclick={() => void cycleStackLayer(-1)}
              >
                <ChevronLeft size={12} />
              </button>
              <span class="flex items-center gap-1 px-1 font-mono text-micro text-textMuted tabular-nums" data-testid="browser-pick-layer">
                <Layers size={10} />
                Layer {(lockedPick.stack_index ?? 0) + 1}/{lockedPick.stack!.length}
              </span>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label="Next layer"
                title="Next overlapping layer (Tab)"
                data-testid="browser-pick-layer-next"
                onclick={() => void cycleStackLayer(1)}
              >
                <ChevronRight size={12} />
              </button>
            </div>
          {/if}
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label={hudDock === "top" ? "Dock inspector at bottom" : "Dock inspector at top"}
            title={hudDock === "top" ? "Move panel to bottom" : "Move panel to top"}
            data-testid="browser-pick-dock-flip"
            onclick={() => {
              hudDockOverride = hudDock === "top" ? "bottom" : "top";
            }}
          >
            <ArrowUpDown size={12} />
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label={hudMinimized ? "Expand inspector" : "Minimize inspector"}
            aria-expanded={!hudMinimized}
            title={hudMinimized ? "Expand panel" : "Minimize panel"}
            data-testid="browser-pick-minimize"
            onclick={() => {
              hudMinimized = !hudMinimized;
            }}
          >
            {#if hudMinimized}
              <Maximize2 size={12} />
            {:else}
              <Minimize2 size={12} />
            {/if}
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Unlock selection"
            title="Unlock selection (Esc)"
            data-testid="browser-pick-unlock"
            onclick={unlockSelection}
          >
            <X size={12} />
          </button>
        </div>
      </div>

      {#if !hudMinimized}
        <!-- 4-way DOM navigation + Ancestor Breadcrumb trail -->
        <div class="flex items-center gap-1 min-w-0">
          <div class="flex items-center gap-0.5 shrink-0">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Previous sibling"
              title="Previous sibling (ArrowLeft)"
              data-testid="browser-pick-prev-sibling"
              disabled={!lockedPick.prev_sibling}
              onclick={() => void stepSibling(-1)}
            >
              <ArrowLeft size={12} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Parent element"
              title="Walk to parent element (ArrowUp or [)"
              data-testid="browser-pick-parent"
              disabled={(lockedPick.ancestors?.length ?? 0) === 0}
              onclick={() => void stepAncestor(1)}
            >
              <ArrowUp size={12} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Child element"
              title="Walk down to child element (ArrowDown or ])"
              data-testid="browser-pick-child"
              disabled={lockedAncestorDepth <= 0 && (lockedPick.children?.length ?? 0) === 0}
              onclick={() => void stepAncestor(-1)}
            >
              <ArrowDown size={12} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Next sibling"
              title="Next sibling (ArrowRight)"
              data-testid="browser-pick-next-sibling"
              disabled={!lockedPick.next_sibling}
              onclick={() => void stepSibling(1)}
            >
              <ArrowRight size={12} />
            </button>
          </div>
          <div
            class="flex flex-1 min-w-0 items-center gap-1 overflow-x-auto py-0.5 font-mono text-micro"
            data-testid="browser-pick-breadcrumbs"
          >
            {#each breadcrumbs as crumb, idx (`${crumb.depth}:${crumb.node.selector}:${idx}`)}
              {#if idx > 0}
                <span class="text-textMuted shrink-0">›</span>
              {/if}
              <button
                type="button"
                class="shrink-0 rounded px-1.5 py-0.5 {crumb.active ? 'bg-accent/15 text-accent border border-accent/65 font-medium' : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
                onclick={() => void jumpToAncestorDepth(crumb.depth, crumb.node)}
              >
                {pickDisplayLabel(crumb.node)}
              </button>
            {/each}
          </div>
        </div>

        <!-- Direct children strip -->
        {#if (lockedPick.children?.length ?? 0) > 0}
          <div class="flex items-center gap-1.5 min-w-0" data-testid="browser-pick-children">
            <span class="text-micro text-textMuted shrink-0">Children</span>
            <div class="flex flex-1 min-w-0 items-center gap-1 overflow-x-auto py-0.5 font-mono text-micro">
              {#each lockedPick.children ?? [] as child, idx (`${child.selector}:${idx}`)}
                <button
                  type="button"
                  class="shrink-0 rounded border border-border/65 bg-background/70 px-1.5 py-0.5 text-textPrimary hover:border-accent/65 hover:text-accent"
                  title={child.selector}
                  onclick={() => void inspectNode(child)}
                >
                  {pickDisplayLabel(child)}
                </button>
              {/each}
            </div>
          </div>
        {/if}

      <!-- Tabs + Quick Copy bar -->
      <div class="flex flex-wrap items-center justify-between gap-1.5">
        <div
          class="gp-segmented"
          class:gp-liquid-tabs={macos}
          data-size="sm"
          role="tablist"
          aria-label="Inspector details"
        >
          {#each INSPECTOR_TABS as tab (tab.id)}
            <button
              type="button"
              role="tab"
              class="gp-seg-btn"
              aria-selected={activeTab === tab.id}
              data-active={activeTab === tab.id}
              data-testid="browser-pick-tab-{tab.id}"
              onclick={() => (activeTab = tab.id)}
            >
              {#if macos && activeTab === tab.id}
                <span
                  class="gp-liquid-selection gp-gpu"
                  aria-hidden="true"
                  in:receiveSelection={{ key: "inspector-tab" }}
                  out:sendSelection={{ key: "inspector-tab" }}
                ></span>
              {/if}
              <span>{tab.label}</span>
            </button>
          {/each}
        </div>

        <div class="flex flex-wrap items-center gap-1">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            title="Copy CSS selector (C)"
            data-testid="browser-pick-copy-selector"
            onclick={() => void copySelector()}
          >
            {#if copiedKind === "selector"}<Check size={11} class="text-ok" />{:else}<Copy size={11} />{/if}
            <span>{copiedKind === "selector" ? "Copied" : "Copy selector"}</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            title="Copy computed styles"
            data-testid="browser-pick-copy-styles"
            disabled={!formatComputedStylesCss(lockedPick)}
            onclick={() => void copyStyles()}
          >
            {#if copiedKind === "styles"}<Check size={11} class="text-ok" />{:else}<Copy size={11} />{/if}
            <span>{copiedKind === "styles" ? "Copied" : "Copy styles"}</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            title="Copy HTML snippet"
            data-testid="browser-pick-copy-html"
            onclick={() => void copyHtml()}
          >
            {#if copiedKind === "html"}<Check size={11} class="text-ok" />{:else}<Copy size={11} />{/if}
            <span>{copiedKind === "html" ? "Copied" : "Copy HTML"}</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            title="Copy cropped element image"
            data-testid="browser-pick-copy-image"
            onclick={() => void copyElementImage()}
          >
            {#if copiedKind === "image"}<Check size={11} class="text-ok" />{:else}<Image size={11} />{/if}
            <span>{copiedKind === "image" ? "Copied" : "Copy image"}</span>
          </button>
        </div>
      </div>

      <!-- Tab content drawer -->
      <div class="min-h-0 max-h-36 overflow-y-auto rounded-lg border border-border/35 bg-background/80 p-2 text-meta">
        {#if activeTab === "info"}
          <div class="space-y-1.5" data-testid="browser-pick-panel-info">
            <div class="flex items-start gap-2">
              <span class="w-24 shrink-0 text-textMuted">Selector</span>
              <span class="font-mono text-textPrimary break-all select-text">{lockedPick.selector}</span>
            </div>
            {#if lockedPick.test_id}
              <div class="flex items-start gap-2">
                <span class="w-24 shrink-0 text-textMuted">Test ID</span>
                <span class="font-mono text-ok select-text">{lockedPick.test_id}</span>
              </div>
            {/if}
            {#if lockedPick.role || lockedPick.accessible_name}
              <div class="flex items-start gap-2">
                <span class="w-24 shrink-0 text-textMuted">Accessibility</span>
                <span class="text-textPrimary select-text">
                  {#if lockedPick.role}<span class="font-mono">{lockedPick.role}</span>{/if}
                  {#if lockedPick.role && lockedPick.accessible_name} · {/if}
                  {#if lockedPick.accessible_name}<span>"{lockedPick.accessible_name}"</span>{/if}
                </span>
              </div>
            {/if}
            {#if lockedPick.text}
              <div class="flex items-start gap-2">
                <span class="w-24 shrink-0 text-textMuted">Text</span>
                <span class="text-textPrimary break-words select-text">{lockedPick.text}</span>
              </div>
            {/if}
            {#if lockedPick.url}
              <div class="flex items-start gap-2">
                <span class="w-24 shrink-0 text-textMuted">URL</span>
                <span class="font-mono text-textMuted break-all select-text">{lockedPick.url}</span>
              </div>
            {/if}
            {#if lockedPick.in_iframe && lockedPick.frame_url}
              <div class="flex items-start gap-2">
                <span class="w-24 shrink-0 text-textMuted">Frame URL</span>
                <span class="font-mono text-info break-all select-text">{lockedPick.frame_url}</span>
              </div>
            {/if}
            {#if lockedPick.in_shadow_dom}
              <div class="flex items-start gap-2">
                <span class="w-24 shrink-0 text-textMuted">Shadow host</span>
                <span class="font-mono text-warn break-all select-text">{lockedPick.shadow_host || "open shadow root"}</span>
              </div>
            {/if}
            {#if (lockedPick.attributes?.length ?? 0) > 0}
              <div class="flex items-start gap-2">
                <span class="w-24 shrink-0 text-textMuted">Attributes</span>
                <div class="flex flex-wrap gap-1 min-w-0">
                  {#each lockedPick.attributes ?? [] as attr, i (`${attr.name}:${i}`)}
                    <span class="gp-chip font-mono" data-size="inline" data-tone="neutral">
                      {attr.name}="{attr.value}"
                    </span>
                  {/each}
                </div>
              </div>
            {/if}
          </div>
        {:else if activeTab === "styles"}
          <div class="space-y-1.5" data-testid="browser-pick-panel-styles">
            {#if lockedPick.styles}
              <div class="flex flex-wrap items-center gap-3 pb-1">
                {#if lockedPick.styles.color}
                  <span class="inline-flex items-center gap-1.5 font-mono text-micro text-textPrimary">
                    <span
                      class="inline-block h-3 w-3 rounded-sm border border-edge"
                      style="background-color:{lockedPick.styles.color}"
                    ></span>
                    <span>Color: {lockedPick.styles.color}</span>
                  </span>
                {/if}
                {#if lockedPick.styles.background_color}
                  <span class="inline-flex items-center gap-1.5 font-mono text-micro text-textPrimary">
                    <span
                      class="inline-block h-3 w-3 rounded-sm border border-edge"
                      style="background-color:{lockedPick.styles.background_color}"
                    ></span>
                    <span>Background: {lockedPick.styles.background_color}</span>
                  </span>
                {/if}
              </div>
              {#if styleRows.length > 0}
                <div class="grid grid-cols-2 gap-x-4 gap-y-1">
                  {#each styleRows as row (row.label)}
                    <div class="flex items-center justify-between gap-2 min-w-0">
                      <span class="text-textMuted shrink-0">{row.label}</span>
                      <span class="font-mono text-micro text-textPrimary truncate">{row.value}</span>
                    </div>
                  {/each}
                </div>
              {:else}
                <div class="text-textMuted">No non-default computed styles reported.</div>
              {/if}
            {:else}
              <div class="text-textMuted">Computed styles unavailable for this selection.</div>
            {/if}
          </div>
        {:else if activeTab === "box"}
          <div class="flex flex-col items-center justify-center py-1" data-testid="browser-pick-panel-box">
            <div class="w-full max-w-sm rounded border border-warn/65 bg-warn/15 p-1.5 text-center font-mono text-micro">
              <div class="flex items-center justify-between text-warn px-1">
                <span>margin</span>
                <span class="tabular-nums">{fmtSide(boxModelSides.margin.top)}</span>
                <span></span>
              </div>
              <div class="flex items-center gap-1.5 mt-1">
                <span class="w-7 text-warn tabular-nums shrink-0">{fmtSide(boxModelSides.margin.left)}</span>
                <div class="flex-1 rounded border border-border/65 bg-surface p-1.5">
                  <div class="flex items-center justify-between text-textMuted px-1">
                    <span>border</span>
                    <span class="tabular-nums">{fmtSide(boxModelSides.border.top)}</span>
                    <span></span>
                  </div>
                  <div class="flex items-center gap-1.5 mt-1">
                    <span class="w-6 text-textMuted tabular-nums shrink-0">{fmtSide(boxModelSides.border.left)}</span>
                    <div class="flex-1 rounded border border-ok/65 bg-ok/15 p-1.5">
                      <div class="flex items-center justify-between text-ok px-1">
                        <span>padding</span>
                        <span class="tabular-nums">{fmtSide(boxModelSides.padding.top)}</span>
                        <span></span>
                      </div>
                      <div class="flex items-center gap-1.5 mt-1">
                        <span class="w-6 text-ok tabular-nums shrink-0">{fmtSide(boxModelSides.padding.left)}</span>
                        <div class="flex-1 rounded border border-accent bg-accent/15 px-2 py-1 text-accent font-medium tabular-nums">
                          {contentBoxSize.width} × {contentBoxSize.height}
                        </div>
                        <span class="w-6 text-ok tabular-nums shrink-0">{fmtSide(boxModelSides.padding.right)}</span>
                      </div>
                      <div class="text-ok tabular-nums mt-0.5">{fmtSide(boxModelSides.padding.bottom)}</div>
                    </div>
                    <span class="w-6 text-textMuted tabular-nums shrink-0">{fmtSide(boxModelSides.border.right)}</span>
                  </div>
                  <div class="text-textMuted tabular-nums mt-0.5">{fmtSide(boxModelSides.border.bottom)}</div>
                </div>
                <span class="w-7 text-warn tabular-nums shrink-0">{fmtSide(boxModelSides.margin.right)}</span>
              </div>
              <div class="text-warn tabular-nums mt-0.5">{fmtSide(boxModelSides.margin.bottom)}</div>
            </div>
          </div>
        {:else if activeTab === "html"}
          <pre
            class="font-mono text-micro text-textPrimary whitespace-pre-wrap break-all select-text"
            data-testid="browser-pick-panel-html"
          >{lockedPick.html_snippet || `<${lockedPick.tag}>`}</pre>
        {/if}
      </div>

      {#if inspectError}
        <div class="text-micro text-danger" role="status">{inspectError}</div>
      {/if}

      <!-- Agent Send bar -->
      {#if onConfirmSend}
        {#if picks.length > 0}
          <div class="flex flex-wrap items-center gap-1" data-testid="browser-pick-tray">
            {#each picks as item, idx (`${item.selector}:${idx}`)}
              <span class="gp-chip" data-kind="removable" data-tone="accent">
                <span class="font-mono truncate max-w-44">{idx + 1}. {pickDisplayLabel(item)}</span>
                <button
                  type="button"
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Remove {pickDisplayLabel(item)}"
                  onclick={() => removePick(idx)}
                >
                  ×
                </button>
              </span>
            {/each}
          </div>
        {/if}

        <div class="flex flex-wrap items-center gap-1.5">
          <input
            bind:value={note}
            type="text"
            placeholder="Add a note for the agent…"
            aria-label="Note for agent"
            data-testid="browser-pick-note"
            class="gp-field flex-1 min-w-36"
            data-size="sm"
          />
          <select
            aria-label="Send target"
            title="Choose where to send this selection"
            data-testid="browser-pick-target"
            class="gp-select max-w-44 shrink-0 text-micro!"
            data-size="sm"
            value={targetSelectValue}
            onchange={handleTargetChange}
          >
            {#each maviThreadOptions as thread (thread.key)}
              <option value="mavi:{thread.key}">Mavi: {thread.title}</option>
            {/each}
            <option value="mavi_new">New Mavi thread</option>
            {#if allowTerminalTarget}
              <option value="terminal">
                {terminalAgentLabel ? `Terminal: ${terminalAgentLabel}` : "Terminal agent"}
              </option>
            {/if}
          </select>
          <button
            type="button"
            class="gp-chip cursor-pointer shrink-0"
            data-tone={includeStyles ? "accent" : "neutral"}
            aria-pressed={includeStyles}
            data-testid="browser-pick-include-styles"
            onclick={() => (includeStyles = !includeStyles)}
          >
            Include styles
          </button>
          <button
            type="button"
            class="gp-btn shrink-0 {lockedInPicksIndex >= 0 ? 'border-accent/65 text-accent' : ''}"
            data-size="sm"
            aria-pressed={lockedInPicksIndex >= 0}
            title={lockedInPicksIndex >= 0 ? "Remove from multi-pick list" : "Add locked element to multi-pick list"}
            data-testid="browser-pick-add"
            onclick={toggleLockedInPicks}
          >
            {#if lockedInPicksIndex >= 0}
              <Check size={11} class="text-ok" />
              <span>In list</span>
            {:else}
              <Plus size={11} />
              <span>Add</span>
            {/if}
          </button>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-variant="primary"
            data-size="sm"
            title="Send selection (Enter)"
            data-testid="browser-pick-send"
            disabled={sending || busy || effectivePicks.length === 0}
            onclick={() => void confirmSend()}
          >
            {#if sending || busy}
              <LoaderCircle size={11} class="animate-spin" />
            {:else}
              <Send size={11} />
            {/if}
            <span>{sendButtonLabel}</span>
          </button>
        </div>
      {/if}
      {/if}
    </div>
  {:else if picks.length > 0 && onConfirmSend}
    <!-- Compact multi-pick send bar when unlocked with queued picks -->
    <div
      class="absolute bottom-2.5 left-1/2 -translate-x-1/2 w-[min(760px,calc(100%-20px))] flex flex-col gap-1.5 gp-card p-2 shadow-float cursor-default"
      data-testid="browser-pick-tray-bar"
      onpointerenter={() => {
        hoverCursor = null;
      }}
      onpointermove={stopBubble}
      onpointerdown={stopBubble}
      onclick={stopBubble}
      onwheel={stopBubble}
    >
      <div class="flex flex-wrap items-center gap-1" data-testid="browser-pick-tray">
        {#each picks as item, idx (`${item.selector}:${idx}`)}
          <span class="gp-chip" data-kind="removable" data-tone="accent">
            <span class="font-mono truncate max-w-44">{idx + 1}. {pickDisplayLabel(item)}</span>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Remove {pickDisplayLabel(item)}"
              onclick={() => removePick(idx)}
            >
              ×
            </button>
          </span>
        {/each}
      </div>
      {#if inspectError}
        <div class="text-micro text-danger" role="status">{inspectError}</div>
      {/if}
      <div class="flex flex-wrap items-center gap-1.5">
        <input
          bind:value={note}
          type="text"
          placeholder="Add a note for the agent…"
          aria-label="Note for agent"
          data-testid="browser-pick-note"
          class="gp-field flex-1 min-w-36"
          data-size="sm"
        />
        <select
          aria-label="Send target"
          title="Choose where to send this selection"
          data-testid="browser-pick-target"
          class="gp-select max-w-44 shrink-0 text-micro!"
          data-size="sm"
          value={targetSelectValue}
          onchange={handleTargetChange}
        >
          {#each maviThreadOptions as thread (thread.key)}
            <option value="mavi:{thread.key}">Mavi: {thread.title}</option>
          {/each}
          <option value="mavi_new">New Mavi thread</option>
          {#if allowTerminalTarget}
            <option value="terminal">
              {terminalAgentLabel ? `Terminal: ${terminalAgentLabel}` : "Terminal agent"}
            </option>
          {/if}
        </select>
        <button
          type="button"
          class="gp-chip cursor-pointer shrink-0"
          data-tone={includeStyles ? "accent" : "neutral"}
          aria-pressed={includeStyles}
          data-testid="browser-pick-include-styles"
          onclick={() => (includeStyles = !includeStyles)}
        >
          Include styles
        </button>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-variant="primary"
          data-size="sm"
          data-testid="browser-pick-send"
          disabled={sending || busy}
          onclick={() => void confirmSend()}
        >
          <Send size={11} />
          <span>{sendButtonLabel}</span>
        </button>
      </div>
    </div>
  {/if}
</div>
