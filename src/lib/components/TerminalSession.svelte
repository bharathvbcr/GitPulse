<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import "../styles/terminal.css";
  import type { HostOS } from "../platform";
  import { platformChord } from "../ui/platformCopy";
  import { isHtmlFile } from "../files/htmlPreview";
  import { isSvgFile } from "../files/svgPreview";
  import { displayName, sameRepo, type PathIdentityOptions } from "../repos/paths";
  import type { LinkAction } from "../terminal/links";
  import { PAGE_TEXT_REFUSAL, takesPageText } from "../terminal/agentPromptText";
  import type { ResolvedPathTarget } from "../files/explorerFolder";

  interface TermDims {
    cols: number;
    rows: number;
  }

  /**
   * Every real fit relayouts the grid and fires the PTY resize IPC, while
   * ResizeObserver also callbacks on pure style repaints and zero-size
   * (hidden / mid-layout) states. Refit only when the proposed grid differs
   * from the live one; an unusable proposal skips rather than guesses.
   *
   * With tabs this earns its keep a second time: an inactive tab is
   * `display:none`, so its observer fires with a zero rect on every strip
   * change. Those proposals are unusable and must be skipped, not rounded to
   * a 1x1 grid the shell would then be told about.
   *
   * `rendered` is whether the terminal's element has a box at all, and it
   * outranks the proposal. Inside `display: none` `getComputedStyle` answers
   * with the declared `100%`, which the fit addon's `parseInt` reads as a
   * 100 px box: a confident, usable-looking 11 x 6 (measured in Chrome and
   * WebKit). A proposal made without a box is therefore not evidence about
   * the grid, whatever it says.
   */
  export function shouldRefit(
    current: TermDims | null,
    proposed?: TermDims | null,
    rendered = true,
  ): boolean {
    if (!rendered) return false;
    if (!proposed || !Number.isFinite(proposed.cols) || !Number.isFinite(proposed.rows)) {
      return false;
    }
    if (proposed.cols < 1 || proposed.rows < 1) return false;
    if (!current || !Number.isFinite(current.cols) || !Number.isFinite(current.rows)) {
      return true;
    }
    return (
      Math.round(proposed.cols) !== Math.round(current.cols) ||
      Math.round(proposed.rows) !== Math.round(current.rows)
    );
  }
  /**
   * A colour xterm will accept for a translucent surface.
   *
   * `css.toColor` in @xterm/xterm 6.0.0 parses `#rgb`, `#rgba`, `#rrggbb` and
   * `#rrggbbaa` itself and sends everything else through a canvas probe that
   * THROWS `css.toColor: Unsupported css format` when the sampled alpha is not
   * 255. `getComputedStyle` normalises a translucent token to
   * `rgba(20, 26, 41, 0.5)`, which takes exactly that path — so the alpha has to
   * be re-spelled as hex here, at the boundary the constraint belongs to, rather
   * than left for the terminal to parse and reject.
   *
   * Anything already hex, or any form this cannot read, is passed through
   * untouched: xterm's own parser is a better judge of it than a guess is.
   */
  export function hexColor(value: string): string {
    // `transparent` is a keyword, not a function, and it takes the canvas path
    // too -- where it samples alpha 0 and throws just as `rgba(…, 0.5)` does.
    if (value === "transparent") return "#00000000";
    const channels = value.match(/^rgba?\(([^)]+)\)$/i);
    if (!channels) return value;
    const parts = channels[1].split(/[\s,/]+/).filter(Boolean).map(Number);
    if (parts.length < 3 || parts.slice(0, 3).some((n) => !Number.isFinite(n))) return value;
    const alpha = parts.length > 3 && Number.isFinite(parts[3]) ? parts[3] : 1;
    const byte = (n: number) =>
      Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, "0");
    const opacity = alpha >= 1 ? "" : byte(alpha * 255);
    return `#${parts.slice(0, 3).map(byte).join("")}${opacity}`;
  }

  function hexWithAlpha(value: string, alpha: number): string {
    const clean = hexColor(value).trim();
    const byte = (n: number) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, "0");
    const alphaHex = byte(alpha * 255);
    if (/^#[0-9a-f]{6}$/i.test(clean)) return `${clean.toLowerCase()}${alphaHex}`;
    if (/^#[0-9a-f]{3}$/i.test(clean)) {
      const r = clean[1], g = clean[2], b = clean[3];
      return `#${r}${r}${g}${g}${b}${b}${alphaHex}`.toLowerCase();
    }
    const triplet = clean.match(/^(\d{1,3})\s+(\d{1,3})\s+(\d{1,3})$/);
    if (triplet) {
      return `#${byte(Number(triplet[1]))}${byte(Number(triplet[2]))}${byte(Number(triplet[3]))}${alphaHex}`;
    }
    return "#809eff52";
  }

  /**
   * The palette xterm is given, from a reader of CSS tokens.
   *
   * Every value that can be translucent is spelled in a form xterm parses on
   * its own (`hexColor`). Derives selectionBackground from `--accent-color`
   * and populates all 16 ANSI colors from derived theme tokens (or optional
   * `--gp-ansi-*` overrides).
   */
  export function buildTermTheme(v: (name: string, fallback: string) => string): Record<string, string> {
    const accent = v("--accent-color", "#809eff");
    const fg = v("--text-primary", "#e9edf8");
    const bg = hexColor(v("--bg-terminal", "#141a29"));
    const muted = v("--text-muted", "#8b949e");
    const red = v("--gp-ansi-red", v("--color-danger", "#f87171"));
    const green = v("--gp-ansi-green", v("--color-ok", "#34d399"));
    const yellow = v("--gp-ansi-yellow", v("--color-warn", "#fbbf24"));
    const blue = v("--gp-ansi-blue", v("--color-info", "#60a5fa"));
    const magenta = v("--gp-ansi-magenta", v("--c-syntax-keyword", "#c084fc"));
    const cyan = v("--gp-ansi-cyan", v("--c-syntax-type", "#22d3ee"));
    return {
      background: bg,
      foreground: fg,
      cursor: accent,
      // The glyph drawn INSIDE a block cursor, so it is a foreground and stays
      // opaque even when the surface behind it does not.
      cursorAccent: v("--bg-surface", "#141a29"),
      selectionBackground: hexWithAlpha(accent, 0.32),
      black: v("--gp-ansi-black", v("--bg-surface", "#1e293b")),
      red,
      green,
      yellow,
      blue,
      magenta,
      cyan,
      white: v("--gp-ansi-white", fg),
      brightBlack: v("--gp-ansi-bright-black", muted),
      brightRed: v("--gp-ansi-bright-red", red),
      brightGreen: v("--gp-ansi-bright-green", green),
      brightYellow: v("--gp-ansi-bright-yellow", yellow),
      brightBlue: v("--gp-ansi-bright-blue", blue),
      brightMagenta: v("--gp-ansi-bright-magenta", magenta),
      brightCyan: v("--gp-ansi-bright-cyan", cyan),
      brightWhite: v("--gp-ansi-bright-white", fg),
    };
  }

  /**
   * The find bar's highlight colours, from the same reader. They are theme
   * roles held to 4.5:1 on the terminal's surface, so a match shows in both
   * appearances and under a custom palette.
   */
  export function buildSearchDecorations(v: (name: string, fallback: string) => string) {
    const match = hexColor(v("--color-warn", "#b79538"));
    const active = hexColor(v("--accent-color", "#809eff"));
    return {
      matchBorder: match,
      matchOverviewRuler: match,
      activeMatchBorder: active,
      activeMatchColorOverviewRuler: active,
    };
  }

  /**
   * Whether two palettes are the same colours. Setting a theme on xterm
   * rebuilds its colour set and refreshes the glyph atlas whether or not
   * anything changed, so an unchanged palette is not set again.
   */
  export function sameTheme(a: Record<string, string> | null, b: Record<string, string> | null): boolean {
    if (!a || !b) return false;
    const keys = Object.keys(a);
    return keys.length === Object.keys(b).length && keys.every((key) => a[key] === b[key]);
  }

  /**
   * Whether a hex colour produced by `hexColor` carries sub-opaque alpha, so
   * xterm only enables `allowTransparency` when the surface actually uses it
   * (preserving the opaque WebGL fast-path on solid dark/light themes).
   */
  export function isTranslucentHexColor(value: string | undefined): boolean {
    if (!value) return false;
    if (/^#[0-9a-f]{4}$/i.test(value)) return value[4].toLowerCase() !== "f";
    if (/^#[0-9a-f]{8}$/i.test(value)) return value.slice(7, 9).toLowerCase() !== "ff";
    return false;
  }

  export const MAX_CROSS_REPO_PROBES = 12;

  export interface TerminalLinkProbeResult {
    target: ResolvedPathTarget | null;
    error: string | null;
  }

  /**
   * Probes a resolved terminal file or external path against disk using
   * metadata-only `resolvePathTarget` calls without reading file bytes.
   *
   * Search order for `"file"` actions:
   * 1. Primary base (`resolved.repoPath ?? workPath`) with `resolved.path`, then `fallbackPath`.
   * 2. Live OSC 7 CWD (`activeOsc7Path`) when it differs from `primaryBase`.
   * 3. Other open repository tabs (capped at `MAX_CROSS_REPO_PROBES`) when no
   *    specific `repoPath` was already matched, so bare relative paths printed
   *    by an agent working across repos still open cleanly.
   */
  export async function probeTerminalLinkTarget(
    resolved: Extract<LinkAction, { kind: "file" | "external" }>,
    options: {
      workPath: string;
      activeOsc7Path: string | null;
      openRepoPaths: readonly string[];
      pathOpts: PathIdentityOptions;
      probe: (path: string, baseDir?: string | null) => Promise<ResolvedPathTarget>;
      isCurrent?: () => boolean;
    },
  ): Promise<TerminalLinkProbeResult> {
    const isCurrent = options.isCurrent ?? (() => true);
    let lastProbe: ResolvedPathTarget | null = null;
    let firstError: string | null = null;

    const tryProbe = async (rawPath: string, baseDir?: string | null): Promise<ResolvedPathTarget | null> => {
      if (!isCurrent()) return null;
      try {
        const result = await options.probe(rawPath, baseDir);
        if (!isCurrent()) return null;
        if (result.exists) return result;
        if (!lastProbe || (!lastProbe.folderPath && result.folderPath)) {
          lastProbe = result;
        }
      } catch (err) {
        if (!firstError) {
          firstError = err instanceof Error ? err.message : String(err);
        }
      }
      return null;
    };

    if (resolved.kind === "external") {
      const hit = await tryProbe(resolved.rawPath, options.activeOsc7Path ?? options.workPath);
      return { target: hit ?? lastProbe, error: hit ? null : firstError };
    }

    const primaryBase = resolved.repoPath ?? options.workPath;
    const triedBases: string[] = [];
    const probeAtBase = async (base: string): Promise<ResolvedPathTarget | null> => {
      if (!base || triedBases.some((seen) => sameRepo(seen, base, options.pathOpts))) {
        return null;
      }
      triedBases.push(base);
      const direct = await tryProbe(resolved.path, base);
      if (direct || !isCurrent()) return direct;
      if (resolved.fallbackPath) {
        return tryProbe(resolved.fallbackPath, base);
      }
      return null;
    };

    const primaryHit = await probeAtBase(primaryBase);
    if (primaryHit || !isCurrent()) return { target: primaryHit, error: null };

    if (options.activeOsc7Path) {
      const cwdHit = await probeAtBase(options.activeOsc7Path);
      if (cwdHit || !isCurrent()) return { target: cwdHit, error: null };
    }

    if (!resolved.repoPath) {
      let probedTabs = 0;
      for (const tabPath of options.openRepoPaths) {
        if (!isCurrent() || probedTabs >= MAX_CROSS_REPO_PROBES) break;
        if (!tabPath || triedBases.some((seen) => sameRepo(seen, tabPath, options.pathOpts))) {
          continue;
        }
        probedTabs += 1;
        const tabHit = await probeAtBase(tabPath);
        if (tabHit || !isCurrent()) return { target: tabHit, error: null };
      }
    }

    return { target: lastProbe, error: firstError };
  }

  /** Hover tooltip text for a resolved terminal link action. */
  export function formatTerminalLinkTitle(
    action: LinkAction,
    options: {
      os: HostOS;
      canSplit: boolean;
      browserSession?: boolean;
    },
  ): string {
    if (action.kind === "url") {
      return options.browserSession
        ? `Open ${action.url} in a browser session (the address bar's ↗ opens it in your browser)`
        : `Open ${action.url} in your browser`;
    }
    const chord = platformChord("⌘-click", "Ctrl+click", options.os);
    if (action.kind === "file") {
      const at =
        action.line === null
          ? ""
          : ` (line ${action.line}${action.column === null ? "" : `, column ${action.column}`})`;
      const verb = (isHtmlFile(action.path) || isSvgFile(action.path)) && action.line === null ? "Preview" : "Open";
      if (action.repoPath) {
        const repoName = displayName(action.repoPath);
        return options.canSplit
          ? `${verb} ${action.path} in ${repoName}${at} beside terminal (${chord} to open repo)`
          : `${verb} ${action.path} in ${repoName}${at}`;
      }
      return options.canSplit
        ? `${verb} ${action.path}${at} beside terminal (${chord} for Code view)`
        : `${verb} ${action.path}${at}`;
    }
    if (action.kind === "external") {
      if (action.repoPath && action.repoRelativePath === "") {
        return `Open ${displayName(action.repoPath)} in Explorer`;
      }
      const at =
        action.line === null
          ? ""
          : ` (line ${action.line}${action.column === null ? "" : `, column ${action.column}`})`;
      const verb =
        (isHtmlFile(action.rawPath) || isSvgFile(action.rawPath)) && action.line === null
          ? "Preview"
          : "Open";
      return options.canSplit
        ? `${verb} ${action.rawPath}${at} beside terminal (${chord} for Code view)`
        : `${verb} ${action.rawPath}${at}`;
    }
    return action.reason;
  }
</script>

<script lang="ts">
  import { linesToClearOverlay, overlayRowsFor } from "../terminal/findClearance";
  import { onMount, tick, untrack } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { isTauri } from "../platform";
  import { hostPlatform } from "../stores/platformStore";
  import { invoke } from "../ipc/invoke";
  import { Terminal as XTerm, type ILinkProvider, type IMarker, type ITerminalAddon } from "@xterm/xterm";
  import { SearchAddon } from "@xterm/addon-search";
  import { SerializeAddon } from "@xterm/addon-serialize";
  import { Unicode11Addon } from "@xterm/addon-unicode11";
  import { UnicodeGraphemesAddon } from "@xterm/addon-unicode-graphemes";
  import { WebglAddon } from "@xterm/addon-webgl";
  import {
    installUnicodeGraphemesAndMode2027,
    type GraphemeModeController,
  } from "../terminal/graphemeMode";
  import "@xterm/xterm/css/xterm.css";
  import AlertCircle from "@lucide/svelte/icons/alert-circle";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Check from "@lucide/svelte/icons/check";
  import Clipboard from "@lucide/svelte/icons/clipboard";
  import Columns from "@lucide/svelte/icons/columns";
  import Copy from "@lucide/svelte/icons/copy";
  import Eye from "@lucide/svelte/icons/eye";
  import FileCode from "@lucide/svelte/icons/file-code";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import RotateCw from "@lucide/svelte/icons/rotate-cw";
  import Search from "@lucide/svelte/icons/search";
  import ChevronUp from "@lucide/svelte/icons/chevron-up";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import X from "@lucide/svelte/icons/x";
  import Minus from "@lucide/svelte/icons/minus";
  import Plus from "@lucide/svelte/icons/plus";
  import ArrowDownToLine from "@lucide/svelte/icons/arrow-down-to-line";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import FileText from "@lucide/svelte/icons/file-text";
  import Send from "@lucide/svelte/icons/send";
  import Terminal from "@lucide/svelte/icons/terminal";
  import { get } from "svelte/store";
  import { interfaceStore } from "../stores/interfaceStore";
  import { harnessStore } from "../stores/harnessStore";
  import { themeStore } from "../stores/themeStore";
  import { describeError } from "../ui/copy/describeFailure";
  import { createSessionLifecycle } from "../terminal/sessionLifecycle";
  import { settleKill, type KillOutcome } from "../terminal/killOrigin";
  import { CONTEXT_READ_MS, terminalDeadline } from "../terminal/inputQueue";
  import { busyWithOwnProgram, foregroundName, isProvablyIdle, isShellProgram, parseTerminalContext, readSessionContext, type ContextRead, type SessionEnding } from "../terminal/sessionContext";
  import { isEditingElsewhere, isTypingBesideTerminal } from "../keyboard/terminalFocus";
  import { offMacMenuKey } from "../ui/webviewShortcuts";
  import { PASTE_START, planInsert, planPaste } from "../terminal/pasteGuard";
  import { createPasteWait } from "../terminal/pasteWait";
  import { adaptBroadcastInput, broadcastLeavesOut } from "../terminal/broadcastPanes";
  import { composerHold, submitComposedPrompt, type ComposerOutcome } from "../terminal/agentComposer";
  import AgentComposer from "./AgentComposer.svelte";
  import AccessibleTerminalInput from "./AccessibleTerminalInput.svelte";
  import { commandBarHold, isPlainShell } from "../terminal/commandBar";
  import { osScreenReaderState, resolveScreenReaderActive, screenReaderActive } from "../ui/screenReader";
  import { askConfirm } from "../stores/modalStore";
  import { createAckCoalescer, createOutputCredit, planTerminalOutput, type PaintToken } from "../terminal/outputCredit";
  import { createPortRadarGate } from "../terminal/portRadarGate";
  import { createDevServerPreview, RECHECK_MS as DEV_SERVER_RECHECK_MS } from "../terminal/devServerPreview";
  import { createRafWriteQueue, ECHO_WINDOW_MS, LEADING_WRITE_MAX_BYTES, SLOW_LANE_GRACE_MS } from "../terminal/rafWriteQueue";
  import { createFirstCommand, type FirstText } from "../terminal/firstCommand";
  import { scrollbackSnapshots } from "../terminal/scrollbackSnapshot";
  import { createSyncFrameWriter } from "../terminal/syncFrames";
  import { applyHelperTextareaHardening, createEraseGuard, describeTerminalControl, webkit229ChordEvent, type TerminalInputEvent } from "../terminal/eraseGuard";
  import { terminalSessions } from "../terminal/sessionRegistry";
  import { copyText, createCopyFlash, readClipboardText } from "../desktop/clipboard";
  import {
    createSelectToCopyController,
    formatSelectionForAgent,
    formatTerminalMarkdownBlock,
    createOsc52Gate,
    normalizeSelectedText,
    parseOsc52,
  } from "../terminal/copyActions";
  import { createOsc7Tracker, localHostnames } from "../terminal/localHostnames";
  import {
    copyModeMarks,
    dropCopyModeRows,
    enterCopyMode,
    extractCopyModeText,
    handleCopyModeKey,
    INACTIVE_COPY_MODE,
    type CopyModeMark,
    type CopyModeRange,
    type CopyModeState,
    type CopyModeViewport,
  } from "../terminal/copyMode";
  import { createOsc7501Origin } from "../terminal/osc7501Origin";
  import { saveExport } from "../desktop/saveFile";
  import { ptyBus } from "../terminal/ptyBus.tauri";
  import { createTitleCoalescer, launcherLabel, tabLauncherLabel, type CustomLauncherRef, type LauncherKind, type ResumeLaunch } from "../terminal/tabs";
  import { agentPromptArgs, resumeArgs } from "../terminal/launchRequests";
  import { agentProvider, AGY_CONTINUE_SENTINEL, conversationForStart, hostedClaude, resolveTranscriptAnswer, resumers, settleConversation, unindexedExitOffer, type ExitFacts, type ResumeOutcome } from "../terminal/hostedAgent";
  import type { TerminalResume } from "../terminal/sessionLedger";
  import { agentEvents } from "../terminal/agentEvents";
  import { checkTranscripts } from "../terminal/transcripts";
  import {
    effectiveMode,
    PERMISSION_LABELS,
    requiresAcknowledgement,
    type PermissionMode,
  } from "../terminal/agentDefaults";
  import { agentDefaults, loadAgentDefaults } from "../stores/agentDefaultsStore";
  import { reportAttentionAnswered, terminalAttendance } from "../stores/sessionAlertsStore";
  import { PEER_QUIESCENCE_MS, canAutoWakePeerInbox, isBlockingAttention, isTerminalReplyOnly, sessionActivity } from "../terminal/sessionActivity";
  import {
    fetchPeerInboxPending,
    newestWakeFor,
    parsePeerWake,
    peerWakeMatchesTab,
    peerWakeSender,
    persistPeerAutoWake,
    type PeerWake,
  } from "../terminal/peerInbox";
  import { bindTerminalRunThread } from "../workbench/client";
  import { attachWebglAddon, createGpuRenderer, type GpuRenderer, type GpuState } from "../terminal/gpuRenderer";
  import { xtermLogger } from "../terminal/xtermLogger";
  import { createFrameProbe, FRAME_PROBE_OSC, handleFrameProbeCommand } from "../diagnostics/frameProbe";
  import {
    clipEndedTail,
    releaseEndedScrollback,
    rememberEndedTail,
    shouldReleaseEndedBuffer,
  } from "../terminal/endedBuffer";
  import { isRunnerSession, runnerSessionIdFor } from "../terminal/runnerSessions";
  import { reconnectRunnerTab } from "../terminal/runnerReconnect";
  import { reconnectRunnerSession } from "../runners/client";
  import { afterPendingWrites, createEndedHydrator, formatSessionClosedBanner } from "../terminal/endedHydration";
  import type { AgentArtifactRead, TerminalSpawned } from "../terminal/runResult";
  import type { EffectiveIsolation } from "../isolation/types";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { observeResize } from "../dom/observeResize";
  import { watchDevicePixelRatio } from "../dom/devicePixelRatio";
  import { createFitScheduler, FIT_FONT_SETTLE_MS, FIT_OBSERVER_DEFER_MS, FIT_UNZOOM_SETTLE_MS, FIT_WINDOW_SETTLE_MS } from "../terminal/fitSchedule";
  import { terminalResizeLog, type ResizeCause } from "../terminal/resizeLog";
  import { createStartWatch, screenIsBlank, startNoticeText, type StartNotice } from "../terminal/startNotice";
  import { createCellSizeWatch, proposeGrid, readFitMetrics, type FitMetrics } from "../terminal/splitChildGrid";
  import { fitActionForRendererChange } from "../terminal/rendererFit";
  import { pinCellAdvance } from "../terminal/cellAdvance";
  import { followPromptRepaints } from "../terminal/promptRepaint";
  import { boundRepeats } from "../terminal/repeatBound";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { giveUpRustEngine, rustTerminalRefusal, terminalPort } from "../terminal/rust/connection";
  import { diagnostics } from "../diagnostics/diagnostics";
  import { countTerminal, engineSwitchNote, noteEngineFallback } from "../terminal/engineStatus";
  import { cutStart } from "../dom/cutStart";
  import { RustTerminal, type PasteEnd } from "../terminal/rust/rustTerminal";
  import { createScrollFeel, isScrolledBack, prefersReducedMotion, scrollFeelOptions, type ScrollFeel } from "../terminal/scrollFeel";
  import { wheelDiagnostic } from "../terminal/wheelDiagnostic";
  import { createRevealPin } from "../terminal/revealPin";
  import { openExternal } from "../desktop/openExternal";
  import { isLoopbackUrl } from "../browser/browserSession";
  import { terminalLaunchRequests } from "../terminal/launchRequests";
  import { requestRepositoryTrust } from "../repos/repositoryTrust";
  import { repoStore } from "../stores/repoStore";
  import {
    linksForRow,
    resolveLinkAction,
    splitAtHost,
    type LinkBuffer,
    type LinkRange,
    type ResolveLinkOptions,
  } from "../terminal/links";
  import {
    extractTerminalTokenAtCell,
    isCellInTerminalRange,
    requestHtmlViewMode,
    resolveTerminalHtmlCandidate,
    type HtmlViewMode,
    type TerminalHtmlTarget,
  } from "../files/htmlPreview";
  import {
    requestSvgViewMode,
    resolveTerminalSvgCandidate,
    type SvgViewMode,
    type TerminalSvgTarget,
  } from "../files/svgPreview";
  import { consumeReveal, requestReveal, requestTreeReveal } from "../files/revealRequests";
  import {
    clearExplorerBrowseFolder,
    resolvePathTarget,
    setExplorerBrowseFolder,
  } from "../files/explorerFolder";
  import { listFolderFiles } from "../files/repoListing";
  import { isCaseInsensitiveFs } from "../repos/paths";
  import { isAdmitted, type TrustPreview } from "../repos/repositoryTrust";
  import { openTaskForRun } from "../workbench/taskOpen";
  import { noteAttempt } from "../terminal/taskLaunches";
  import { toastStore } from "../stores/toastStore";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit, type PopoverOptions } from "../ui/popover";
  import { keepDetached, listingFamily, parseListing } from "../terminal/detachedSessions";
  import { clipboardImageToPngBase64, clipboardMayHoldFiles, extractClipboardImageFile } from "../terminal/clipboardImage";
  import {
    createCommandBlockTracker,
    createCommandDecorationRing,
    readBlockCommand,
    planCommandInsert,
    extractBlockOutput,
    scanChunkForServerUrl,
    chunkMayHoldUrlScheme,
    SERVER_URL_SCAN_MAX_BYTES,
    formatFailedCommandForAgent,
    parseOsc133,
    parseOsc7501,
    resolveOsc7Subdir,
    type AgentOscStatus,
  } from "../terminal/commandBlocks";
  import { renderBlockChip, type BlockChipAction } from "../terminal/blockChip";
  import { formatDroppedPathsForSession } from "../terminal/dropFormatting";
  import { absoluteIn } from "../files/fileDrag";
  import {
    agentPromptKeymap, clampTerminalFontSize, commandJumpChord, hasRenderedBox, macLineEditing, macOptionOptions, spawnGridSize, terminalScrollbackFor,
    terminalViewChord, terminalSearchSummary,
    TERMINAL_FONT_DEFAULT, TERMINAL_FONT_MIN, TERMINAL_FONT_MAX,
    SEARCH_HIGHLIGHT_LIMIT, SEARCH_QUERY_LIMIT,
  } from "../terminal/viewControls";

  /**
   * One interactive PTY: a shell or agent CLI, its xterm, and nothing else.
   *
   * Extracted from TerminalPanel when tabs arrived. The panel used to hold a
   * single session inline, which is why "switch launcher" had to mean "kill
   * the session you were using" — there was only one to switch. One session
   * per component instance makes N of them a rendering question rather than a
   * lifecycle rewrite, and makes the teardown rule trivially right: this
   * component dying IS the session ending.
   *
   * An inactive instance stays mounted and hidden. Unmounting would dispose
   * the xterm and kill the shell, which is exactly what a tab switch must not
   * do — the same hide-don't-kill rule TerminalDock applies to the whole dock.
   */
  let {
    repoPath,
    checkout,
    tabId,
    launcher,
    initialPrompt,
    initialAutoWake = false,
    purpose,
    kickoffId,
    customLauncher,
    startDir,
    taskRunId,
    resume,
    attachSessionId,
    attachSpawned,
    active,
    onscreen = false,
    warming = false,
    onTitle,
    onChord,
    onStatus = () => {},
    onIsolation = () => {},
    onActivity = () => {},
    onAdmitted,
    onRefused,
    revealSelf,
    confirmCloseSelf,
    onOpenFileSplit,
    onRevealDirectory,
    onOpenSnippetSplit,
    onSendToAgent,
    onInsertInNewShell,
    onAgentStatus,
    onPtyInput,
    arrivedByFocus,
    initialCommand,
    insertCommand,
    broadcasting = false,
    title,
    userNamed = false,
    isActive = false,
    splitSlot = null,
    attentionLabel = null,
    initialPermissionMode = null,
    parentSessionId = null,
    childAlias = null,
    onGridChange = () => {},
  }: {
    /** The repository tab hosting this session: its slot, its Sessions row, its close. */
    repoPath: string;
    /**
     * The checkout the process runs in and whose files its links name, when
     * that is another checkout of the same repository (a hosted agent; see
     * `taskLaunches.hostTabFor`). Absent means `repoPath`.
     */
    checkout?: string;
    tabId: string;
    launcher: LauncherKind;
    initialPrompt?: string;
    initialAutoWake?: boolean;
    /** What this session was launched for; selects the model it starts on (`cmd_terminal_spawn`'s `purpose`). */
    purpose?: "commit";
    /** The kickoff an agent asked for this session with; sent with the spawn (`tabs.ts` `kickoffId`). */
    kickoffId?: string;
    /** The saved launcher this `shell` session runs instead of the login shell (`cmd_terminal_spawn`'s `customLauncherId`). */
    customLauncher?: CustomLauncherRef;
    /** Directory below the checkout to start in; absent starts at its root. */
    startDir?: string;
    taskRunId?: string;
    /** Pick an ended attempt's Claude Code conversation back up, in its own mode. */
    resume?: ResumeLaunch;
    /** Take over this still-running session (left by a reloaded page) instead of starting one. */
    attachSessionId?: string;
    /** `attachSessionId`'s acknowledgement, when its output is already bound on the PTY bus: adopted as it is, not attached again. */
    attachSpawned?: TerminalSpawned;
    initialPermissionMode?: PermissionMode | null;
    parentSessionId?: string | null;
    childAlias?: string | null;
    /** The grid or the cell size changed: what a pane next to this one would hold is worth asking again. */
    onGridChange?: () => void;
    active: boolean;
    /**
     * Whether the user can actually see this session right now — the selected
     * tab of a dock that is itself open, or either half of a split.
     *
     * Distinct from `active`: an active tab inside a collapsed dock is on
     * nobody's screen, and suppressing its notifications would be the one
     * failure this whole feature exists to prevent.
     */
    onscreen?: boolean;
    /**
     * A restored tab taking its session over before anyone has opened it
     * (`terminal/prewarm.ts`). It is laid out but not shown, and its first
     * grid must be the one it will be drawn at: WebGL floors the cell width to
     * device pixels and the DOM renderer does not, so a tab attached at the DOM
     * grid and then shown on WebGL is resized, and a full-screen program in it
     * repaints, on the first frame the reader sees.
     */
    warming?: boolean;
    onTitle: (title: string) => void;
    onStatus?: (status: string) => void;
    /** The isolation the session's process runs under, reported on each start (null: none). */
    onIsolation?: (isolation: EffectiveIsolation | null) => void;
    onActivity?: () => void;
    /** This tab took a session slot (see `SessionHooks.admitted`). */
    onAdmitted?: () => void;
    /** Every slot was taken; true takes the refusal back (see `SessionHooks.refused`). */
    onRefused?: (message: string) => boolean;
    /** Returns true when the panel consumed the event; xterm then ignores it. */
    onChord: (event: KeyboardEvent) => boolean;
    /**
     * Panel-owned "select my tab and focus me", published on this session's
     * registry record so the cross-repository Sessions list can jump to it.
     * The panel owns it because focusing an xterm behind a hidden tab shows
     * nothing.
     */
    revealSelf?: () => void;
    /** The panel's question before a close or a restart; see `TerminalSessionRecord.confirmClose`. */
    confirmCloseSelf?: (ending?: SessionEnding) => Promise<boolean>;
    /** Opens a file inside a split `TerminalFilePane` beside this terminal (same repo, cross-repo, or read-only folder). */
    onOpenFileSplit?: (
      path: string,
      line: number | null,
      column: number | null,
      fallbackPath?: string,
      extra?: { checkout?: string; folderMode?: boolean },
    ) => boolean;
    /** Reveals a repository-relative directory (or root when `""`) in the Explorer sidebar. */
    onRevealDirectory?: (dirPath: string) => void;
    /** Optional broadcast hook fired when the user types into this PTY. */
    onPtyInput?: (data: string, binary: boolean) => void;
    /** Whether this tab is being shown because focus moved into its pane: showing it then leaves focus there. */
    arrivedByFocus?: () => boolean;
    /** Opens a read-only Markdown/text snippet inside a split `TerminalFilePane` beside this terminal. */
    onOpenSnippetSplit?: (title: string, content: string) => boolean;
    /** Sends a reference or formatted failing-command payload to the active/paired agent session. */
    onSendToAgent?: (text: string) => void;
    /** Puts a command on the command line of a new split shell (or shell tab fallback), without running it. */
    onInsertInNewShell?: (command: string, startDir?: string | null) => void;
    /** One-shot shell command written once when a fresh shell PTY starts. */
    initialCommand?: string;
    /** Put on the new shell's command line without Enter. */
    insertCommand?: string;
    /** What is typed in this pane or in another one of its split goes to all of them. */
    broadcasting?: boolean;
    /** Reports Herdr-compatible OSC 7501 agent status updates for the tab badge. */
    onAgentStatus?: (status: AgentOscStatus | null) => void;
    /** What this session is about (a task title), for the Sessions list. */
    title?: string;
    /** True when the reader explicitly named this tab, pinning its ledger title. */
    userNamed?: boolean;
    /** True when this session is the focused pane in its repository's dock. */
    isActive?: boolean;
    /** 1-based visible split slot index when shown in a split layout, or null. */
    splitSlot?: number | null;
    /** Urgent agent attention label (e.g. "Needs input", "Error"), or null. */
    attentionLabel?: string | null;
  } = $props();

  /** Where the process runs and whose files its output names. */
  const workPath = $derived(checkout ?? repoPath);

  /**
   * The backend's id for this PTY, once it has one.
   *
   * Empty until `started`, and deliberately not defaulted to the tab id: a
   * wrong id would tell the notifier that some other session is on screen.
   */
  let nativeSessionId = "";
  let activePtyId = $state("");
  let peerAutoWake = $state(untrack(() => Boolean(initialAutoWake)));
  let peerInboxPending = $state(false);
  /** An OSC 52 clipboard write from a program that is not a local launcher awaits the person's answer. */
  let osc52Asking = $state(false);
  /**
   * The program in this tab's foreground now, as the classifier reads it: the
   * context's `agent`, else its process name. Bounded; `null` when unknown.
   */
  async function readForegroundName(): Promise<string | null> {
    const sessionId = activePtyId;
    if (!sessionId) return null;
    const context = parseTerminalContext(
      await terminalDeadline(invoke<unknown>("cmd_terminal_context", { sessionId }), CONTEXT_READ_MS, "Reading terminal context"),
    );
    // A restart while the read ran: the answer describes another process.
    if (activePtyId !== sessionId) return null;
    return foregroundName(context);
  }
  const osc52Gate = createOsc52Gate({
    readForeground: readForegroundName,
    copy: (text) => {
      void copyAndFlash(text, "Copied via OSC 52", "Couldn't copy terminal OSC 52 payload.");
    },
    onAskChange: (asking) => {
      osc52Asking = asking;
    },
    isLive: () => !disposed,
  });
  /** OSC 7501 statuses name the tab's agent only when a local agent holds the foreground (spec 004 [T-41]). */
  const osc7501Origin = createOsc7501Origin({
    readForeground: readForegroundName,
    emit: (status) => onAgentStatus?.(status),
    isLive: () => !disposed,
  });
  /** OSC 7 cwds are applied only from this machine's own `file://` host. */
  const osc7Tracker = createOsc7Tracker(
    localHostnames,
    (oscPath) => {
      activeOsc7Path = oscPath;
      activeCwdSubdir = resolveOsc7Subdir(workPath, oscPath);
    },
    () => !disposed,
  );
  let peerInboxSender = $state<string | null>(null);
  let peerInboxGeneration = $state(0);
  let peerInboxArrivedAt = $state(0);
  let peerAutoWakeAttemptedGen = $state(0);
  let peerDelivering = $state(false);
  let boundRunThreadId: string | null = null;
  let peerWakeTimer: ReturnType<typeof setTimeout> | null = null;
  let peerFallbackTimer: ReturnType<typeof setTimeout> | null = null;
  /**
   * The permission mode this tab launches with, or null for the CLI's own
   * default. Read once before the spawn because it becomes argv, and a change
   * can only mean the next session.
   */
  let permissionMode: PermissionMode | null = null;
  /**
   * Set when the reader has agreed to this tab running without permission
   * checks. Per tab and per app run — never stored, because the stored thing
   * is the preference and this is the agreement to act on it once.
   *
   * A restart reuses it: the agreement was about this tab, and a reader who
   * pressed restart is not asking to be asked again about a session they are
   * already watching.
   */
  let acknowledgedBypass = $state(false);
  /** Shown instead of a spawn while a bypass launch waits to be agreed to. */
  let awaitingAcknowledgement = $state(false);
  /** The safer answer: initial focus for the bypass prompt. */
  let declineButton = $state<HTMLButtonElement | null>(null);
  let container = $state<HTMLDivElement | null>(null);
  let warning = $state<string | null>(null);
  /** Typing is queued behind a send the host has not answered; retracts itself, separate from `warning`. */
  let slowInput = $state<string | null>(null);
  /** The Rust engine has not answered for a few seconds; it is given up by itself later (`answerWatch.ts`). */
  let engineSilent = $state(false);
  /** What giving up the Rust engine may have cost here. Not a `warning`: the next of those must not hide it. */
  let engineNote = $state<string | null>(null);
  let shellPath = $state("");
  /** Absolute directory the current process started in, as the backend reported it. */
  let startedIn = $state("");
  let exited = $state(false);
  let error = $state<string | null>(null);
  /**
   * The checkout the backend refused to start this session in because it is not
   * trusted, or null. Set from the refusal's kind (never its text) and cleared
   * the next time a start begins, so the error row can offer the trust prompt
   * instead of a sentence that points at the app the person is already in.
   */
  let trustNeeded = $state<string | null>(null);
  let preflightBlocked = $state(false);
  let overridePreflightConflicts = $state(false);
  let spawning = $state(false);
  /** What a pane with nothing on it says about its launch (`startNotice.ts`). */
  let startNotice = $state<StartNotice | null>(null);
  const startWatch = createStartWatch({
    blank() {
      if (!term) return null;
      const blank = screenIsBlank(term.buffer.active);
      // The Rust engine answers for rows it was asked for: the next look reads them.
      if (blank === null) void rowsReady(term.buffer.active.baseY, undefined, "active");
      return blank;
    },
    onNotice(notice) { startNotice = notice; },
    onBlank(received) {
      const grid = term ? `${term.cols}x${term.rows}` : "none";
      diagnostics.warn("terminal:blank", `${nativeSessionId || tabId} (${launcher}) is running with an empty screen: ${received} output bytes received, grid ${grid}, engine ${term instanceof RustTerminal ? "rust" : "xterm"}, renderer ${renderer}, ${onscreen ? "on" : "off"} screen, page ${document.visibilityState}`);
    },
  });
  let findOpen = $state(false);
  let findInput = $state<HTMLInputElement | null>(null);
  let query = $state("");
  let caseSensitive = $state(false);
  let resultIndex = $state(-1);
  let resultCount = $state(0);
  let fontSize = $state(get(interfaceStore).terminalFontSize);
  let scrolledBack = $state(false);
  /** Whether the view was at the tail when the pane left the screen (a pane never shown has not left it). */
  let followedTailAtHide = true;
  const revealPin = createRevealPin();
  let scrollFeel: ScrollFeel | null = null;
  /** What the pointer is currently over, shown in the footer so the target is
   * readable before the click rather than only after it. */
  let hoveredLink = $state<{ title: string; before: string; host: string; after: string } | null>(null);
  let hoveredLinkRaw: string | null = null;
  let hoveredLinkRange: LinkRange | null = null;
  /** Set once xterm is open in its container; a renderer can only attach after. */
  let opened = $state(false);
  /** How this session draws now; on the container as `data-renderer`. */
  let renderer = $state<GpuState>("dom");
  /** Live repository-relative directory from OSC 7 (`""` for root, `null` when outside repo or unknown). */
  let activeCwdSubdir = $state<string | null>(untrack(() => startDir ?? null));
  /** Live absolute working directory from OSC 7, preserved even when the shell `cd`s outside `workPath`. */
  let activeOsc7Path = $state<string | null>(null);
  /** The URL the Preview chip offers: a port this session's own processes listen on (see devServerPreview). */
  let devServerUrl = $state<string | null>(null);
  let dismissedDevServerUrl = $state<string | null>(null);
  /** Live artifact directory reported by Antigravity `SessionStart`, when present. */
  let agentArtifactDir = $state<string | null>(null);
  let lastExitCode = $state<number | null>(null);
  let hasActiveSelection = $state(false);
  let hasCompletedBlock = $state(false);
  let copiedLabel = $state<string | null>(null);
  let contextMenu = $state<{ x: number; y: number } | null>(null);
  /** Counts right-clicks and what overtakes one: a menu still waiting for its rows then does not open. */
  let contextMenuAsked = 0;
  /** How long a right-click waits for a Rust engine's rows. Then the menu opens with what is known. */
  const CONTEXT_ROWS_WITHIN_MS = 500;
  let contextHtmlTarget = $state<TerminalHtmlTarget | null>(null);
  let contextSvgTarget = $state<TerminalSvgTarget | null>(null);
  let consumedInitialCommand = false;
  let suppressSelectToCopy = false;
  const copyFlash = createCopyFlash((on) => {
    if (!on) copiedLabel = null;
  }, 1500);
  const commandBlocks = createCommandBlockTracker();
  const portGate = createPortRadarGate();
  const devServer = createDevServerPreview();
  const commandDecorations = createCommandDecorationRing(64);
  const outputTextDecoder = new TextDecoder("utf-8", { fatal: false });

  function takeInitialCommand(): FirstText | null {
    if (consumedInitialCommand || launcher !== "shell" || attachSessionId) return null;
    const trimmed = initialCommand?.trim() ?? "";
    consumedInitialCommand = true;
    // Only a command Waylode was given as one is sent with Enter.
    if (trimmed) return { text: `${trimmed}\n`, insert: false };
    return insertCommand ? { text: insertCommand, insert: true } : null;
  }

  const firstCommand = createFirstCommand({
    // As one paste where the shell takes those: typed, its key bindings would act on the text.
    send: (first) => {
      const { text, insert } = first, refused = "the terminal took no input";
      if (!insert) return lifecycle?.write(text) ? null : refused;
      if (broadcasting) return "broadcast input was turned on";
      // An empty write says whether input is taken at all.
      if (!lifecycle?.write("")) return refused;
      if (!term?.modes.bracketedPasteMode && !/^[ -~]*$/.test(text)) return "this shell takes text only as keys, and characters outside plain ASCII can act as commands of its line editor";
      // If the shell stops taking pastes meanwhile, the text is not typed instead.
      const pasted = (end: Promise<PasteEnd>) => void end.then((how) => {
        if (how !== "taken" && !disposed) loseFirst(first, how === "lost" ? refused : "the shell stopped taking pastes");
      });
      return insertChecked(text, { focus: false, pasted });
    },
    editing: () => term?.modes.bracketedPasteMode ?? false,
    lost: loseFirst,
  });
  function loseFirst({ text, insert }: FirstText, why: string) {
    warning = `Not ${insert ? "inserted into" : "sent to"} the shell. Reason: ${why.replace(/\.$/, "")}. The command: ${text.trim()}`;
  }

  /** Typing that does not go through the terminal. */
  function typeRaw(data: string, binary = false): boolean {
    firstCommand.typed();
    return lifecycle?.write(data, binary) ?? false;
  }

  async function copyAndFlash(
    text: string,
    flashLabel: string,
    failWarning: string,
  ): Promise<boolean> {
    if (!text) return false;
    const ok = await copyText(text);
    if (ok) {
      warning = null;
      copiedLabel = flashLabel;
      copyFlash.flash();
    } else {
      warning = failWarning;
    }
    return ok;
  }

  const selectToCopy = createSelectToCopyController({
    enabled: () => $interfaceStore.terminalCopyOnSelect && !suppressSelectToCopy,
    hasSelection: () => Boolean(term?.hasSelection()),
    getSelection: () => term?.getSelection() ?? "",
    copy: async (text) => {
      const ok = await copyText(text);
      if (ok) {
        warning = null;
        copiedLabel = "Copied selection";
        copyFlash.flash();
      }
      return ok;
    },
  });

  export async function openAgentArtifact() {
    if (!nativeSessionId) return;
    try {
      const artifact = await invoke<AgentArtifactRead>("cmd_terminal_read_agent_artifact", {
        sessionId: nativeSessionId,
        hintArtifactDir: agentArtifactDir ?? hostedClaude.byTerminal(nativeSessionId)?.artifactDir ?? null,
      });
      if (artifact.repo_relative_path && onOpenFileSplit?.(artifact.repo_relative_path, 1, null)) {
        return;
      }
      if (onOpenSnippetSplit?.(artifact.title, artifact.content)) {
        return;
      }
      warning = "Couldn't open the agent plan beside this terminal.";
    } catch (err) {
      warning = `Couldn't open the agent plan: ${describeError(err, "terminal")}`;
    }
  }

  /** Non-reactive handles: observers and the emulator must not tear down with runes. */
  let term: SessionTerminal | null = null;
  /** This session is not to be given the Rust engine: it failed here, or the reader needs the accessibility tree. */
  let rustRefused = false;
  /** Opens an emulator in this session's host; set while the component is mounted. */
  let mountTerm: ((t: SessionTerminal) => void) | null = null;
  let gpu: GpuRenderer | null = null;
  let stopAgentMeta: (() => void) | null = null;
  /** Frame pacing on request from the program in this terminal (OSC 7700). */
  const frameProbe = createFrameProbe();
  let searchAddon: SearchAddon | null = null;
  let serializeAddon: SerializeAddon | null = null;
  let graphemeMode: GraphemeModeController | null = null;
  let ligaturesAddon: ITerminalAddon | null = null;
  /** The xterm on screen, for what an addon needs an open terminal for. */
  let openXterm: XTerm | null = null;
  let searchKey: string | null = null;
  let linkProvider: { dispose(): void } | null = null;
  let stopResize: (() => void) | null = null;
  let themeObserver: MutationObserver | null = null;
  let lifecycle: ReturnType<typeof createSessionLifecycle> | null = null;
  /**
   * Set once the component is gone. A spawn IPC in flight at that moment still
   * returns a live backend session, which has to be killed rather than adopted
   * into a dead lifecycle.
   */
  let disposed = false;
  /** Outstanding PTY output credit for this view. Released on paint, or on teardown when paint will not happen. */
  const credit = createOutputCredit();
  const titleCoalescer = createTitleCoalescer((stabilized) => {
    onTitle(stabilized);
    if (nativeSessionId) sessionActivity.title(nativeSessionId, stabilized);
  }, 150);

  /** Reads the root's CSS tokens, with a fallback for one that is missing. */
  function tokenReader(): (name: string, fallback: string) => string {
    const css = getComputedStyle(document.documentElement);
    return (name, fallback) => css.getPropertyValue(name).trim() || fallback;
  }

  function termTheme(): Record<string, string> {
    return buildTermTheme(tokenReader());
  }

  /** The palette on the terminal now, so an unchanged one is not set again. */
  let appliedTheme: Record<string, string> | null = null;

  /**
   * The one place a palette reaches xterm. Called from the store effect and
   * from the observer on the root's class/style, which also fires for accent,
   * tab-size and UI-scale changes that leave the palette alone; each set
   * would rebuild the colour set and the glyph atlas of every session, the
   * hidden ones included.
   */
  const DEFAULT_TERM_FONT_STACK =
    "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, 'Liberation Mono', monospace";

  function resolvedTermFontFamily(): string {
    if (typeof document === "undefined" || typeof getComputedStyle !== "function") {
      return DEFAULT_TERM_FONT_STACK;
    }
    const css = getComputedStyle(document.documentElement);
    return (
      css.getPropertyValue("--gp-font-mono").trim() ||
      css.getPropertyValue("--font-mono").trim() ||
      DEFAULT_TERM_FONT_STACK
    );
  }

  // A new font family changes the cell size without changing the box, which no
  // resize observer reports, so it asks for the refit itself.
  function applyTheme() {
    if (!term) return;
    const nextFont = resolvedTermFontFamily();
    const fontChanged = term.options.fontFamily !== nextFont;
    if (fontChanged) {
      term.options.fontFamily = nextFont;
      refitAfterMetricsChange("font");
    }
    const next = termTheme();
    if (sameTheme(appliedTheme, next)) {
      if (fontChanged) gpu?.clearAtlas();
      return;
    }
    appliedTheme = next;
    term.options.theme = next;
    gpu?.clearAtlas();
  }

  /**
   * xterm's buffer in the shape `links.ts` reads it.
   *
   * The per-character column map is built by walking cells rather than by
   * indexing the translated string, because the two disagree wherever a
   * double-width glyph sits: `translateToString` emits one character where the
   * grid spent two cells, and a link range computed from string offsets then
   * underlines text to the left of the link. Cells with width 0 are the
   * placeholders that follow a wide glyph and carry no character of their own.
   */
  function linkBuffer(t: SessionTerminal): LinkBuffer {
    if (t instanceof RustTerminal) return t.linkBuffer();
    const scratch = t.buffer.active.getNullCell();
    return {
      row(index: number) {
        // Re-read the active buffer every call: a program entering the
        // alternate screen swaps it underneath a cached reference.
        const line = t.buffer.active.getLine(index - 1);
        if (!line) return null;
        const chars: string[] = [];
        const columns: number[] = [];
        const widths: number[] = [];
        let column = 1;
        const width = Math.min(line.length, t.cols);
        for (let x = 0; x < width; x++) {
          const cell = line.getCell(x, scratch);
          if (!cell) break;
          const cellWidth = cell.getWidth();
          if (cellWidth === 0) continue;
          // An untouched cell reads as the empty string and occupies a column.
          const text = cell.getChars() || " ";
          for (let i = 0; i < text.length; i++) {
            columns.push(column);
            widths.push(cellWidth);
          }
          chars.push(text);
          column += cellWidth;
        }
        return { isWrapped: line.isWrapped, text: chars.join(""), columns, widths };
      },
    };
  }

  /**
   * Acts on a clicked link — the detected spans and OSC 8 hyperlinks both
   * arrive here, so one policy covers both.
   *
   * A refusal is shown rather than swallowed: a click that silently does
   * nothing is indistinguishable from a click that missed the link, and the
   * reason is the only thing that tells the user the output asked for
   * something GitPulse will not do.
   */
  const pathIdentityOpts: PathIdentityOptions = { caseInsensitive: isCaseInsensitiveFs() };
  let linkActivationSeq = 0;

  function linkResolveOptions(): ResolveLinkOptions {
    return {
      allowExternalPaths: true,
      openRepoPaths: get(repoStore).openTabs.map((t) => t.path).filter(Boolean),
      cwdPath: activeOsc7Path,
      caseInsensitive: pathIdentityOpts.caseInsensitive,
    };
  }

  function resolveLinkInSession(text: string): LinkAction {
    const opts = linkResolveOptions();
    if (activeCwdSubdir) {
      const subAction = resolveLinkAction(text, workPath, activeCwdSubdir, opts);
      if (subAction.kind !== "refused") return subAction;
    }
    return resolveLinkAction(text, workPath, null, opts);
  }

  async function openInSessionCodeView(
    filePath: string,
    line: number | null,
    column: number | null,
    isCurrent: () => boolean,
    preferHostRepo = false,
  ): Promise<void> {
    // `selectFilePath` acts on whichever repository tab is active, so a click
    // in a background repository's terminal would open the path in the wrong
    // checkout. Refuse instead of opening someone else's file.
    const state = get(repoStore);
    const activePath = state.openTabs.find((tab) => tab.id === state.activeTabId)?.path ?? "";
    if (!preferHostRepo && checkout && activePath !== checkout) {
      // A hosted agent's files are in its own checkout, which has no tab
      // until someone asks for one. This click is that ask.
      let ready = false;
      const openedRepo = await repoStore.openRepo(checkout, { onReady: () => { ready = true; } });
      if (!isCurrent()) return;
      if (!openedRepo || !ready) {
        warning = `Couldn't open ${checkout.split(/[\\/]/).pop()} to show ${filePath}.`;
        return;
      }
    } else if ((preferHostRepo || !checkout) && activePath !== repoPath) {
      warning = "Switch to this terminal's repository to open its files.";
      return;
    }
    // Recorded before the selection, so the request is already waiting when
    // the viewer mounts and reads the file. A reference with no line simply
    // opens the file, which is why an unusable request is not an error here.
    clearExplorerBrowseFolder();
    requestReveal(filePath, line, column);
    repoStore.selectFilePath(filePath);
    repoStore.setActiveTab("code");
    warning = null;
  }

  async function openInExternalRepoCodeView(
    targetRepoRoot: string,
    filePath: string,
    line: number | null,
    column: number | null,
    isCurrent: () => boolean,
  ): Promise<void> {
    const openedRepo = await repoStore.openRepo(targetRepoRoot);
    if (!isCurrent()) return;
    if (!openedRepo) {
      warning = `Couldn't open ${displayName(targetRepoRoot)} to show ${filePath}.`;
      return;
    }
    const latestState = get(repoStore);
    const latestActive =
      latestState.openTabs.find((tab) => tab.id === latestState.activeTabId)?.path ?? "";
    if (!sameRepo(latestActive, targetRepoRoot, pathIdentityOpts)) return;
    clearExplorerBrowseFolder();
    requestReveal(filePath, line, column);
    repoStore.selectFilePath(filePath);
    repoStore.setActiveTab("code");
    warning = null;
  }

  function openInBrowseFolderCodeView(
    listing: { folderPath: string; truncated: boolean },
    activeRepoPath: string | null,
    fileName: string | null,
    line: number | null,
    column: number | null,
  ): void {
    repoStore.selectFilePath(null);
    setExplorerBrowseFolder({
      folderPath: listing.folderPath,
      sourceRepoPath: activeRepoPath,
      truncated: listing.truncated,
    });
    if (fileName) {
      if (line !== null) requestReveal(fileName, line, column);
      repoStore.selectFilePath(fileName);
    }
    repoStore.setActiveTab("code", "explorer");
    warning = null;
  }

  async function activateLink(text: string, event?: MouseEvent) {
    const action = resolveLinkAction(text, workPath);
    const resolved = action.kind === "url" ? action : resolveLinkInSession(text);
    if (resolved.kind === "refused") {
      warning = resolved.reason;
      return;
    }
    if (resolved.kind === "url") {
      // A local dev server opens in a browser session beside this terminal,
      // where an agent can be pointed at it; anything else, or a session that
      // cannot open, goes to the system browser as before.
      if (opensInBrowserSession(resolved.url)) {
        try {
          await terminalLaunchRequests.requestBrowser(repoPath, resolved.url);
          return;
        } catch (err) {
          warning = `${resolved.url} opened in your browser: a browser session couldn't (${describeError(err, "terminal")}).`;
        }
      }
      try {
        await openExternal(resolved.url);
      } catch (err) {
        warning = `Couldn't open ${resolved.url}. ${describeError(err, "terminal")}`;
      }
      return;
    }

    const activationSeq = ++linkActivationSeq;
    const isCurrent = () => !disposed && linkActivationSeq === activationSeq;
    const jumpToCodeView = Boolean(event?.metaKey || event?.ctrlKey);

    if (!isTauri()) {
      if (resolved.kind === "file") {
        if (
          !jumpToCodeView &&
          (resolved.repoPath
            ? onOpenFileSplit?.(resolved.path, resolved.line, resolved.column, resolved.fallbackPath, {
                checkout: resolved.repoPath,
                folderMode: false,
              })
            : onOpenFileSplit?.(resolved.path, resolved.line, resolved.column, resolved.fallbackPath))
        ) {
          return;
        }
        if (resolved.repoPath) {
          await openInExternalRepoCodeView(
            resolved.repoPath,
            resolved.path,
            resolved.line,
            resolved.column,
            isCurrent,
          );
          return;
        }
        await openInSessionCodeView(resolved.path, resolved.line, resolved.column, isCurrent);
        return;
      }
      warning = `Opening ${resolved.rawPath} requires the desktop app.`;
      return;
    }

    const displayTarget = resolved.kind === "file" ? resolved.path : resolved.rawPath;
    const openTabsSnapshot = get(repoStore).openTabs;
    const openRepoPaths = openTabsSnapshot.map((t) => t.path).filter(Boolean);
    const { target: probe, error: probeError } = await probeTerminalLinkTarget(resolved, {
      workPath,
      activeOsc7Path,
      openRepoPaths,
      pathOpts: pathIdentityOpts,
      probe: resolvePathTarget,
      isCurrent,
    });
    if (!isCurrent()) return;

    if (!probe || !probe.exists) {
      const ancestor = probe?.folderPath;
      warning = ancestor
        ? `Path not found: ${displayTarget} (nearest folder: ${ancestor})`
        : probeError
          ? `Couldn't resolve ${displayTarget}: ${probeError}`
          : `Path not found: ${displayTarget}`;
      return;
    }

    const state = get(repoStore);
    const activeRepoPath =
      state.openTabs.find((tab) => tab.id === state.activeTabId)?.path ?? repoPath;

    try {
      if (probe.targetKind === "directory") {
        if (
          probe.gitRoot &&
          (sameRepo(probe.gitRoot, repoPath, pathIdentityOpts) ||
            sameRepo(probe.gitRoot, workPath, pathIdentityOpts))
        ) {
          const relDir = probe.relativeToGitRoot ?? "";
          clearExplorerBrowseFolder();
          if (onRevealDirectory) {
            onRevealDirectory(relDir);
          } else {
            if (relDir) requestTreeReveal(relDir);
            repoStore.setActiveTab("code", "explorer");
          }
          warning = null;
          return;
        }
        if (probe.gitRoot) {
          const openedRepo = await repoStore.openRepo(probe.gitRoot);
          if (!isCurrent()) return;
          if (!openedRepo) {
            warning = `Couldn't open ${displayName(probe.gitRoot)}.`;
            return;
          }
          const latestState = get(repoStore);
          const latestActive =
            latestState.openTabs.find((tab) => tab.id === latestState.activeTabId)?.path ?? "";
          if (!sameRepo(latestActive, probe.gitRoot, pathIdentityOpts)) return;
          clearExplorerBrowseFolder();
          if (probe.relativeToGitRoot) requestTreeReveal(probe.relativeToGitRoot);
          repoStore.setActiveTab("code", "explorer");
          warning = null;
          return;
        }
        if (!probe.folderPath) {
          warning = `Cannot open filesystem root: ${probe.canonicalPath}`;
          return;
        }
        const listing = await listFolderFiles(probe.canonicalPath);
        if (!isCurrent()) return;
        openInBrowseFolderCodeView(listing, activeRepoPath, null, null, null);
        return;
      }

      if (probe.targetKind === "file") {
        // F1 — Inside current repo or session checkout.
        const inWorkPath = Boolean(
          probe.gitRoot && sameRepo(probe.gitRoot, workPath, pathIdentityOpts),
        );
        const inHostRepo = Boolean(
          probe.gitRoot && sameRepo(probe.gitRoot, repoPath, pathIdentityOpts),
        );
        if (probe.gitRoot && (inWorkPath || inHostRepo) && probe.relativeToGitRoot) {
          if (
            !jumpToCodeView &&
            onOpenFileSplit?.(probe.relativeToGitRoot, resolved.line, resolved.column, undefined, {
              checkout: inWorkPath ? checkout : repoPath,
              folderMode: false,
            })
          ) {
            warning = null;
            return;
          }
          await openInSessionCodeView(
            probe.relativeToGitRoot,
            resolved.line,
            resolved.column,
            isCurrent,
            !inWorkPath && inHostRepo,
          );
          return;
        }

        // F2 — Inside another Git repository.
        if (probe.gitRoot && probe.relativeToGitRoot) {
          if (jumpToCodeView) {
            await openInExternalRepoCodeView(
              probe.gitRoot,
              probe.relativeToGitRoot,
              resolved.line,
              resolved.column,
              isCurrent,
            );
            return;
          }
          const currentTabs = get(repoStore).openTabs;
          let trusted = currentTabs.some(
            (tab) => !tab.trustRequired && sameRepo(tab.path, probe.gitRoot!, pathIdentityOpts),
          );
          if (!trusted) {
            try {
              const preview = await invoke<TrustPreview>("cmd_repository_trust", {
                repoPath: probe.gitRoot,
              });
              if (!isCurrent()) return;
              trusted = isAdmitted(preview);
            } catch {
              trusted = false;
            }
          }
          if (trusted) {
            if (
              onOpenFileSplit?.(probe.relativeToGitRoot, resolved.line, resolved.column, undefined, {
                checkout: probe.gitRoot,
                folderMode: false,
              })
            ) {
              warning = null;
              return;
            }
            await openInExternalRepoCodeView(
              probe.gitRoot,
              probe.relativeToGitRoot,
              resolved.line,
              resolved.column,
              isCurrent,
            );
            return;
          }
          if (probe.folderPath && probe.fileName) {
            const listing = await listFolderFiles(probe.folderPath);
            if (!isCurrent()) return;
            if (
              onOpenFileSplit?.(probe.fileName, resolved.line, resolved.column, undefined, {
                checkout: listing.folderPath,
                folderMode: true,
              })
            ) {
              warning = null;
              return;
            }
            openInBrowseFolderCodeView(
              listing,
              activeRepoPath,
              probe.fileName,
              resolved.line,
              resolved.column,
            );
            return;
          }
          warning = `Couldn't open ${displayTarget}.`;
          return;
        }

        // F3 — Non-git file on disk (e.g. ~/... or standalone folder).
        if (!probe.folderPath || !probe.fileName) {
          warning = `Couldn't open ${probe.canonicalPath}.`;
          return;
        }
        const listing = await listFolderFiles(probe.folderPath);
        if (!isCurrent()) return;
        if (
          !jumpToCodeView &&
          onOpenFileSplit?.(probe.fileName, resolved.line, resolved.column, undefined, {
            checkout: listing.folderPath,
            folderMode: true,
          })
        ) {
          warning = null;
          return;
        }
        openInBrowseFolderCodeView(
          listing,
          activeRepoPath,
          probe.fileName,
          resolved.line,
          resolved.column,
        );
        return;
      }

      warning = `Path not found: ${displayTarget}`;
    } catch (err) {
      if (isCurrent()) {
        warning = `Couldn't open ${displayTarget}: ${describeError(err, "terminal")}`;
      }
    }
  }

  /** Whether a clicked link goes to a browser session rather than the system browser. */
  function opensInBrowserSession(url: string): boolean {
    return get(hostPlatform).browser_sessions && isLoopbackUrl(url);
  }

  /** Hover text for a link, so the target is readable before it is clicked. */
  function linkTitle(text: string) {
    const action = resolveLinkInSession(text);
    const title = formatTerminalLinkTitle(action, {
      os: $hostPlatform.os,
      canSplit: Boolean(onOpenFileSplit),
      browserSession: action.kind === "url" && opensInBrowserSession(action.url),
    });
    return { title, ...(action.kind === "url" ? splitAtHost(title) : { before: "", host: "", after: title }) };
  }

  /** The status row says where the link under the pointer goes; null: there is none. */
  function hoverLink(target: string | null, range: LinkRange | null = null) {
    hoveredLinkRaw = target;
    hoveredLinkRange = range;
    hoveredLink = target === null ? null : linkTitle(target);
  }

  function pointerTerminalCell(event: MouseEvent): { row1: number; col1: number } | null {
    const current = term;
    const hostEl = container;
    if (!current || !hostEl || current.cols <= 0 || current.rows <= 0) return null;
    const screen = hostEl.querySelector<HTMLElement>(".xterm-screen") ?? hostEl;
    const rect = screen.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const col0 = Math.floor(((event.clientX - rect.left) / rect.width) * current.cols);
    const row0 = Math.floor(((event.clientY - rect.top) / rect.height) * current.rows);
    if (col0 < 0 || col0 >= current.cols || row0 < 0 || row0 >= current.rows) return null;
    return { row1: current.buffer.active.viewportY + row0 + 1, col1: col0 + 1 };
  }

  function tokenUnderTerminalPointer(cell: { row1: number; col1: number } | null): string | null {
    const current = term;
    if (!current || !cell) return null;
    try {
      return extractTerminalTokenAtCell(linkBuffer(current), cell.row1, cell.col1);
    } catch {
      return null;
    }
  }

  async function openContextHtml(target: TerminalHtmlTarget, mode: HtmlViewMode) {
    if (mode === "preview") {
      consumeReveal(target.path);
      if (target.fallbackPath) consumeReveal(target.fallbackPath);
    }
    requestHtmlViewMode(workPath, target.path, mode, Date.now(), target.fallbackPath);
    const revealLine = mode === "preview" ? null : target.line;
    const revealColumn = mode === "preview" ? null : target.column;
    if (onOpenFileSplit?.(target.path, revealLine, revealColumn, target.fallbackPath)) {
      return;
    }
    const state = get(repoStore);
    const activePath = state.openTabs.find((tab) => tab.id === state.activeTabId)?.path ?? "";
    if (checkout && activePath !== checkout) {
      let ready = false;
      const openedRepo = await repoStore.openRepo(checkout, { onReady: () => { ready = true; } });
      if (!openedRepo || !ready) {
        warning = `Couldn't open ${checkout.split(/[\\/]/).pop()} to show ${target.path}.`;
        return;
      }
    } else if (!checkout && activePath !== repoPath) {
      warning = "Switch to this terminal's repository to open its files.";
      return;
    }
    clearExplorerBrowseFolder();
    if (revealLine !== null) requestReveal(target.path, revealLine, revealColumn);
    repoStore.selectFilePath(target.path);
    repoStore.setActiveTab("code", "explorer");
  }

  async function openContextSvg(target: TerminalSvgTarget, mode: SvgViewMode) {
    if (mode === "preview") {
      consumeReveal(target.path);
      if (target.fallbackPath) consumeReveal(target.fallbackPath);
    }
    requestSvgViewMode(workPath, target.path, mode, Date.now(), target.fallbackPath);
    const revealLine = mode === "preview" ? null : target.line;
    const revealColumn = mode === "preview" ? null : target.column;
    if (onOpenFileSplit?.(target.path, revealLine, revealColumn, target.fallbackPath)) {
      return;
    }
    const state = get(repoStore);
    const activePath = state.openTabs.find((tab) => tab.id === state.activeTabId)?.path ?? "";
    if (checkout && activePath !== checkout) {
      let ready = false;
      const openedRepo = await repoStore.openRepo(checkout, { onReady: () => { ready = true; } });
      if (!openedRepo || !ready) {
        warning = `Couldn't open ${checkout.split(/[\\/]/).pop()} to show ${target.path}.`;
        return;
      }
    } else if (!checkout && activePath !== repoPath) {
      warning = "Switch to this terminal's repository to open its files.";
      return;
    }
    clearExplorerBrowseFolder();
    if (revealLine !== null) requestReveal(target.path, revealLine, revealColumn);
    repoStore.selectFilePath(target.path);
    repoStore.setActiveTab("code", "explorer");
  }

  /** Rows of history this session keeps: its kind's setting, see `terminalScrollbackFor`. */
  function sessionScrollback(): number {
    return terminalScrollbackFor({ launcher, taskRunId }, get(interfaceStore));
  }

  type SessionTerminal = XTerm | RustTerminal;
  const TERM_LINE_HEIGHT = 1.15;

  /** The Rust engine when it is chosen, this webview can run it and nothing here rules it out; else xterm. */
  function buildTerm(): SessionTerminal {
    const prefs = get(interfaceStore);
    const srActive = resolveScreenReaderActive(
      prefs.screenReaderMode,
      get(osScreenReaderState),
      prefs.terminalScreenReader,
    );
    // It draws with WebGL and nothing else, so GPU drawing turned off rules it out too.
    if (!prefs.terminalRustEngine || !prefs.terminalGpu || rustRefused || srActive) return buildXterm();
    const refusal = rustTerminalRefusal();
    if (refusal !== null) { noteEngineFallback(refusal); return buildXterm(); }
    const { os } = get(hostPlatform);
    const created = new RustTerminal(terminalPort, {
      fontFamily: resolvedTermFontFamily(), fontSize, lineHeight: TERM_LINE_HEIGHT, scrollback: sessionScrollback(), theme: termTheme(),
      macOptionIsMeta: macOptionOptions(os, prefs.terminalOptionAsMeta).macOptionIsMeta,
      smooth: prefs.terminalSmoothWheel && !prefersReducedMotion(), mac: os === "macos",
      openLink: (event, uri) => { void activateLink(uri, event); },
      hoverLink: (link) => hoverLink(link?.uri ?? null, link?.range),
    });
    created.onSlow((slow) => { engineSilent = slow; });
    created.onFailure((reason) => { void fallBackToXterm(reason); });
    return created;
  }

  /**
   * The Rust terminal that hands over to xterm. `term` is empty until that stands, and what the
   * person sends meanwhile all goes through this one: past it, it would overtake what is still in it.
   */
  let leaving: RustTerminal | null = null;

  /** Takes this terminal out of the count Settings shows. */
  let uncountTerminal: (() => void) | null = null;

  /** Longest the Rust engine may take to hand over its screen before it counts as gone. */
  const HANDOVER_MS = 3000;

  /**
   * Goes on in xterm. An engine that still answers hands over its screen and
   * history; `term` is empty while it does, so output that arrives waits under
   * its credit and is painted, in order, by `ensureTerm`. From one that
   * crashed or hangs nothing comes, and the host shows the session again from
   * the output it keeps.
   */
  async function fallBackToXterm(reason: string, chosen = false) {
    const from = term;
    if (!(from instanceof RustTerminal) || disposed) return;
    rustRefused = true;
    engineSilent = false;
    if (!chosen) {
      diagnostics.warn("terminal:engine", `The Rust terminal engine stopped: ${reason}`);
      noteEngineFallback(reason);
    }
    const focused = document.activeElement === from.textarea;
    let kept: Uint8Array | null = null;
    if (from.failed === null) {
      term = null;
      leaving = from;
      linkProvider = null;
      const until = performance.now() + HANDOVER_MS;
      kept = await Promise.race([from.serialize(), new Promise<null>((resolve) => setTimeout(resolve, HANDOVER_MS, null))]);
      // What the person types meanwhile still goes through it.
      await from.inputSent(Math.max(0, until - performance.now()));
    }
    const lost = from.unsentInput;
    leaving = null;
    from.dispose();
    hoverLink(null);
    if (disposed) return;
    // Nothing below waits until the new terminal stands, so no output can fall between the two.
    const shownAgain = kept === null ? showAgain() : null;
    commandDecorations.clear();
    commandBlocks.clear();
    hasCompletedBlock = false;
    term = null;
    linkProvider = null;
    const next = buildTerm();
    // The screen was saved at this size: written to any other, its last rows are cut off by the resize that follows.
    next.resize(from.cols, from.rows);
    if (kept) {
      unreadOutput += 1;
      next.write(kept, () => { unreadOutput -= 1; });
    }
    adoptTerm(next);
    mountTerm?.(next);
    fitNow("swap");
    if (focused) next.focus();
    engineNote = engineSwitchNote({ why: kept !== null || chosen ? "asked" : from.ran ? "stopped" : "never ran", ...lost });
    if (shownAgain && !(await shownAgain) && from.used && !disposed) {
      next.writeln("\r\n\x1b[2m[the terminal engine stopped; earlier output is gone]\x1b[0m");
    }
  }

  /** Asks the host for this session's output again, for a view that lost what it had. */
  function showAgain(): Promise<boolean> {
    for (const owed of credit.releaseAll()) acknowledgeOutput(owed.sessionId, owed.bytes);
    return lifecycle?.reattach({
      settled() { acks.flush(); return acks.answered(); },
      holds: async (sessionId) => {
        const listed = await invoke<unknown>("cmd_terminal_sessions");
        return Array.isArray(listed) && listed.some((row) => parseListing(row)?.id === sessionId);
      },
      attach(sessionId) {
        const { rows, cols } = spawnGridSize(term ? proposeGrid(term) : undefined, hasRenderedBox(container));
        lifecycle?.startedAt(rows, cols);
        return withOutput((onOutput) => invoke<TerminalSpawned>("cmd_terminal_attach", { sessionId, rows, cols, onOutput }));
      },
    }) ?? Promise.resolve(false);
  }

  function buildXterm(): XTerm {
    const created = new XTerm({
      fontFamily: resolvedTermFontFamily(),
      fontSize,
      lineHeight: TERM_LINE_HEIGHT,
      ...macOptionOptions(get(hostPlatform).os, get(interfaceStore).terminalOptionAsMeta),
      // The official search addon uses xterm's proposed decoration API.
      allowProposedApi: true,
      logger: xtermLogger,
      cursorBlink: true,
      convertEol: false,
      theme: termTheme(),
      // Required before `open()` for a non-opaque background, and not
      // changeable afterwards. Its documented cost falls on the texture-atlas
      // renderer, which an on-screen session now uses (`gpuRenderer.ts`); the
      // DOM renderer a hidden or lost session falls back to draws the
      // background as a plain CSS colour.
      allowTransparency: isTranslucentHexColor(termTheme().background),
      scrollback: sessionScrollback(),
      // Wheel feel: see `terminal/scrollFeel.ts` and docs/PERFORMANCE.md (2026-11-06).
      ...scrollFeelOptions(get(interfaceStore).terminalSmoothWheel),
      screenReaderMode: resolveScreenReaderActive(
        get(interfaceStore).screenReaderMode,
        get(osScreenReaderState),
        get(interfaceStore).terminalScreenReader,
      ),
      /**
       * OSC 8 hyperlinks — the ones a program embeds in its own output.
       * `allowNonHttpProtocols` stays false so xterm drops a non-web target
       * before `activate` ever sees it; `activateLink` then applies the same
       * allowlist again. The duplication is deliberate: xterm's filter lives
       * in its OSC provider only, so it protects this path and not the
       * detected-span path, and only one of the two is a GitPulse decision.
       */
      linkHandler: {
        activate: (event, text) => { void activateLink(text, event); },
        hover: (_event, text, range) => hoverLink(text, range),
        leave: () => hoverLink(null),
        allowNonHttpProtocols: false,
      },
    });
    // Before anything is written, and before `adoptTerm` follows prompts on the same input handler.
    boundRepeats(created);
    // xterm's built-in width table is Unicode 6, which gives every emoji one
    // cell while the font draws two. Both newer tables are loaded before
    // anything is written. The terminal starts on Unicode 11, as the Rust engine
    // counts (crates/waylode-term/vt/src/width.rs): a screen handed over between
    // the two must not change its columns. A program that measures whole grapheme
    // clusters turns them on with DEC mode 2027 (`CSI ? 2027 h`).
    graphemeMode?.dispose();
    graphemeMode = installUnicodeGraphemesAndMode2027(
      created,
      Unicode11Addon,
      UnicodeGraphemesAddon,
      false,
    );
    searchAddon = new SearchAddon({ highlightLimit: SEARCH_HIGHLIGHT_LIMIT });
    created.loadAddon(searchAddon);
    serializeAddon = new SerializeAddon();
    created.loadAddon(serializeAddon);
    searchAddon.onDidChangeResults((result) => {
      resultIndex = result.resultIndex;
      resultCount = result.resultCount;
    });
    return created;
  }

  function ensureTerm(): SessionTerminal | null {
    if (!term) adoptTerm(buildTerm());
    return term;
  }

  /** Everything a session hears from its emulator, whichever that is. */
  function adoptTerm(created: SessionTerminal) {
    /**
     * URLs and repository file references in ordinary output, which carries
     * no OSC 8 markup at all — compilers, test runners and `git status` print
     * plain text. Scanning happens on hover of a row xterm has not already
     * asked about, so the per-call cost lands on a mousemove and is bounded
     * inside `linksForRow`.
     */
    const links: ILinkProvider = {
      provideLinks(bufferLineNumber, callback) {
        if (disposed || !term) { callback(undefined); return; }
        try {
          // A span GitPulse will refuse to open is not decorated as a link at
          // all. Underlining it and then doing nothing on click is the worse
          // option: the affordance would promise something the policy has
          // already decided against, and a user who clicks twice learns to
          // distrust the underline rather than the output.
          const found = linksForRow(linkBuffer(created), bufferLineNumber)
            .filter((link) => resolveLinkInSession(link.text).kind !== "refused");
          callback(found.length ? found.map((link) => ({
            range: link.range,
            text: link.text,
            activate: (event, text) => { void activateLink(text, event); },
            hover: () => hoverLink(link.text, link.range),
            leave: () => hoverLink(null),
          })) : undefined);
        } catch {
          // A buffer read that races a reset must not break linkification for
          // the rest of the session; this row simply has no links this time.
          callback(undefined);
        }
      },
    };
    linkProvider = created.registerLinkProvider(links);
    // Every frame drawn, not only a scroll: a full scrollback moves rows, and a new font size cells, without one.
    created.onRender(() => {
      if (copyMode.active && term === created) drawCopyMode();
    });
    created.onScroll(() => {
      scrolledBack = isScrolledBack(created.buffer.active);
      // The viewport settling after a show, not the reader (terminal/revealPin.ts): back to the tail.
      // Not from inside this event: the viewport is still handling the scroll that raised it, and ignores a nested one.
      // The Rust engine has no viewport of its own to settle.
      if (!(created instanceof RustTerminal) && revealPin.shouldRepin(scrolledBack)) repinToTail(created);
    });
    created.onData((data) => {
      // Behind the paste that waits: the terminal says it again then.
      if (pasteWait.hold(() => created.input(data, false))) return;
      // A cursor or attribute report asked for by an ended session's replayed output: nobody is waiting for it.
      if (endedReplaying && isTerminalReplyOnly(data)) return;
      const shape = describeTerminalControl(data);
      if (shape) {
        const line = `pty-input ${shape.detail}`;
        if (shape.printable > 0) console.info("[gitpulse-terminal]", line);
        else console.debug("[gitpulse-terminal]", line);
      }
      // The reader answering whatever the agent last asked; xterm's own
      // replies (focus, cursor reports) are told apart inside. When something
      // stood, the notifier is told too, or it would replay the question and
      // leave its banner up.
      // Only typing opens the echo window: a TUI with mouse tracking or focus
      // reporting sends xterm replies continuously, which must not keep it open.
      if (!isTerminalReplyOnly(data)) lastKeystrokeAt = performance.now();
      if (!isTerminalReplyOnly(data)) firstCommand.typed();
      // Before the ask below is marked answered: an answer typed here is not broadcast.
      onPtyInput?.(data, false);
      if (nativeSessionId && sessionActivity.input(nativeSessionId, data)) reportAttentionAnswered(nativeSessionId);
      lifecycle?.write(data);
    });
    created.onBinary((data) => {
      const send = () => {
        if (pasteWait.hold(send)) return;
        lifecycle?.write(data, true);
        onPtyInput?.(data, true);
      };
      send();
    });
    // The renderer benches (scripts/tui-redraw-bench.mjs) ask for frame
    // pacing from inside the session. The answer goes back as the terminal's
    // own reply, not as typing; see diagnostics/frameProbe.ts.
    created.parser.registerOscHandler(FRAME_PROBE_OSC, (payload) => {
      // Asked before this view: the program that did is not waiting, and the answer would be typed into another.
      if (replaying) return true;
      const reply = handleFrameProbeCommand(frameProbe, payload);
      if (reply) created.input(reply, false);
      return true;
    });
    created.parser.registerOscHandler(7, (payload) => {
      osc7Tracker.onPayload(payload);
      return true;
    });
    created.parser.registerOscHandler(133, (payload) => {
      const mark = parseOsc133(payload);
      if (mark) {
        commandBlocks.onMark(mark, () => created.registerMarker(0));
        portGate.mark(mark.kind, Date.now());
        if (mark.kind === "prompt_start" && !replaying) firstCommand.prompt();
        if (mark.kind === "command_finished") {
          // A server stopped with Ctrl-C ends its command: ask now, not at the next tick.
          if (devServerUrl) askDevServerRadar({ commandEnded: true });
          lastExitCode = mark.exitCode;
          hasCompletedBlock = commandBlocks.lastCompletedBlock() !== null;
          const detail = commandBlocks.lastFinishedDetail();
          if (detail && created.buffer.active.type !== "alternate" && detail.promptMarker.line >= 0) {
            const cursorAbs = created.buffer.active.baseY + created.buffer.active.cursorY;
            const decMarker = created.registerMarker(detail.promptMarker.line - cursorAbs);
            if (decMarker) {
              const decoration = created.registerDecoration({
                // Each engine gets back the marker it made.
                marker: decMarker as IMarker,
                anchor: "right",
                width: 1,
              });
              if (!decoration) {
                decMarker.dispose();
              } else {
                commandDecorations.push({ marker: decMarker, decoration });
                decoration.onRender((el) => {
                  const failed = detail.exitCode !== null && detail.exitCode !== 0;
                  const readDetailBlock = async () => {
                    await rowsReady(detail.promptMarker.line, (detail.outputEndMarker?.line ?? detail.promptMarker.line) + 1);
                    if (disposed || !term || detail.promptMarker.isDisposed) return null;
                    const { command: cmd, cut } = readBlockCommand(term.buffer.active, {
                      promptLine: detail.promptMarker.line,
                      outputStartLine: detail.outputStartMarker && !detail.outputStartMarker.isDisposed
                        ? detail.outputStartMarker.line
                        : null,
                    });
                    const out =
                      detail.outputStartMarker &&
                      !detail.outputStartMarker.isDisposed &&
                      detail.outputEndMarker &&
                      !detail.outputEndMarker.isDisposed
                        ? extractBlockOutput(term.buffer.active, {
                            outputStartLine: detail.outputStartMarker.line,
                            outputEndLine: detail.outputEndMarker.line,
                          })
                        : "";
                    return { cmd, cut, out: normalizeSelectedText(out) };
                  };
                  const actions: BlockChipAction[] = [
                    {
                      testId: "terminal-osc133-copy-block",
                      label: "Copy",
                      title: "Copy command output (Shift+Click to include $ command)",
                      ariaLabel: "Copy command output; hold Shift to include the command",
                      onPress: async (ev) => {
                        const blk = await readDetailBlock();
                        if (!blk) return;
                        const payload = ev.shiftKey && blk.cmd
                          ? normalizeSelectedText(`$ ${blk.cmd}\n${blk.out}`)
                          : (blk.out || blk.cmd);
                        if (!payload) {
                          warning = "Command block produced no copyable output.";
                          return;
                        }
                        void copyAndFlash(
                          payload,
                          ev.shiftKey && blk.cmd ? "Copied cmd+output" : "Copied block",
                          "Couldn't copy command block output.",
                        );
                      },
                    },
                  ];
                  if (onInsertInNewShell) {
                    actions.push({
                      testId: "terminal-osc133-rerun-shell",
                      label: "To shell",
                      title: "Insert this command into a new split shell; you send it with Enter",
                      ariaLabel: "Insert this command into a new split shell, without running it",
                      onPress: async () => {
                        const blk = await readDetailBlock();
                        if (!blk?.cmd) {
                          warning = "No command text recorded for this block.";
                          return;
                        }
                        const plan = planCommandInsert(blk.cmd, blk.cut);
                        if ("refused" in plan) { warning = plan.refused; return; }
                        onInsertInNewShell(plan.text, activeCwdSubdir);
                      },
                    });
                  }
                  if (failed) {
                    actions.push({
                      testId: "terminal-osc133-ask-agent",
                      label: "Ask agent",
                      title: "Send failing command and output to active agent terminal",
                      ariaLabel: "Ask the agent about this failed command by sending the command and its output",
                      danger: true,
                      onPress: async () => {
                        const blk = await readDetailBlock();
                        if (!blk) return;
                        const formatted = formatFailedCommandForAgent({
                          command: blk.cmd,
                          exitCode: detail.exitCode,
                          durationMs: detail.durationMs,
                          cwd: activeCwdSubdir,
                          output: blk.out,
                        });
                        if (onSendToAgent) {
                          onSendToAgent(`${formatted}\n`);
                        } else {
                          void copyAndFlash(
                            formatted,
                            "Copied failure",
                            "Couldn't copy failing command & output.",
                          );
                        }
                      },
                    });
                  }
                  renderBlockChip(el, detail, actions);
                });
              }
            }
          }
        } else if (mark.kind === "command_executed") {
          lastExitCode = null;
        }
      }
      return true;
    });
    // After the handler of 133 above, which takes the sequence. The Rust engine does this itself.
    if (created instanceof XTerm) followPromptRepaints(created);
    created.parser.registerOscHandler(7501, (payload) => {
      const parsed = parseOsc7501(payload);
      if (parsed) osc7501Origin.onStatus(parsed.state === "clear" ? null : parsed);
      return true;
    });
    created.onResize(({ cols, rows }) => {
      // Rows are wrapped anew: the marks would name other text.
      exitCopyMode();
      container?.setAttribute("data-grid", `${cols}x${rows}`);
      if (!startingAtGrid) lifecycle?.resize(rows, cols, fitCause);
      onGridChange();
    });
    // OSC 0/2: what the running program calls itself. A shell configured to
    // report its directory, or an agent CLI reporting its task, then names its
    // own tab — which is the whole reason a tab strip beats a session counter.
    created.onTitleChange((nextTitle) => { titleCoalescer.push(nextTitle); });
    // xterm forwards nearly every keystroke to the PTY, so a tab chord typed
    // with the terminal focused — which is where it will always be typed —
    // reaches the shell instead of the strip unless it is intercepted here.
    // Returning false is what stops the write; anything the panel declines
    // falls through to the shell untouched.
    created.attachCustomKeyEventHandler((event) => {
      if (copyMode.active) return false;
      if (event.type !== "keydown") return true;
      if (handleViewChord(event)) return false;
      return !onChord(event);
    });
    // Fired for the keys xterm writes to the PTY. In screen reader mode it
    // leaves the keydown uncancelled, so Shift+Tab would also move focus out of
    // the terminal and every written key would reach the window shortcuts, and
    // WebView2 would reload the page on the shell's own Ctrl+R.
    // The Rust engine is never used in that mode.
    if (!(created instanceof RustTerminal)) created.onKey(({ domEvent }) => {
      if (created.options.screenReaderMode !== true) return;
      domEvent.stopPropagation();
      if (domEvent.key === "Tab") domEvent.preventDefault();
      if (offMacMenuKey(domEvent)) domEvent.preventDefault();
    });
    created.onSelectionChange(() => {
      hasActiveSelection = created.hasSelection();
      selectToCopy.onSelectionChange();
    });
    // Every OSC 52 write goes through the tab's consent gate: a local agent
    // launcher's is copied, anything else (a shell that has `ssh`ed away, `cat`
    // of a hostile file) asks once for this tab (spec 004 [T-04]).
    created.parser.registerOscHandler(52, (payload) => {
      // The clipboard has moved on since a session that is shown again printed this.
      if (replaying) return true;
      const decoded = parseOsc52(payload);
      if (decoded !== null) void osc52Gate.write(decoded);
      return true;
    });
    term = created;
    exitCopyMode();
    replaying = false;
    endedReplaying = false;
    appliedTheme = termTheme();
    if (!disposed) {
      for (const token of credit.flush()) paintOutput(token);
    }
  }

  /**
   * Released credit is owed here and sent once per frame (or at once past
   * `ACK_FLUSH_THRESHOLD`), not as one IPC call per 4 KiB chunk. Teardown
   * flushes it synchronously. One the backend refused before running it is
   * sent again (`createAckCoalescer`); one that fails for good is a warning,
   * not the end of keyboard input to a process that is still running.
   */
  const acks = createAckCoalescer((sessionId, bytes) => invoke("cmd_terminal_ack", { sessionId, bytes }), undefined, {
    onError(sessionId, err) {
      if (lifecycle?.isCurrent(sessionId)) lifecycle.warn(`Output acknowledgement failed: ${describeError(err, "terminal")}`);
    },
  });

  /** Cancel (0x18): aborts an escape sequence a gap in the output cut short. */
  const CAN = Uint8Array.of(0x18);

  function acknowledgeOutput(sessionId: string, bytes: number) {
    if (bytes <= 0) return;
    acks.add(sessionId, bytes);
  }

  /**
   * Frame-budgeted write coalescer: merges whole DEC ?2026-safe chunks emitted
   * inside one animation frame into a single `term.write` call (with a 16 ms
   * backstop timer so hidden windows still return PTY output credit).
   */
  /** When the reader last typed (performance.now()); output soon after it is an echo. */
  let lastKeystrokeAt = -Infinity;
  /** When the PTY was last started (performance.now()): its first output is never held back. */
  let startedAt = performance.now();
  const rafWrites = createRafWriteQueue({
    leadingBytes: LEADING_WRITE_MAX_BYTES,
    leadingWhen: () => performance.now() - lastKeystrokeAt < ECHO_WINDOW_MS,
    slow: () => !onscreen && performance.now() - startedAt > SLOW_LANE_GRACE_MS,
    write(bytes, written) {
      if (!term || disposed) throw new Error("the terminal is closed");
      term.write(bytes, written);
    },
    onError(err) {
      lifecycle?.fail(`Terminal output was not painted: ${describeError(err, "terminal")}`, true);
    },
  });

  /**
   * The pane came on screen: write what the slow lane was holding now, so it
   * shows current output rather than up to one slow interval behind.
   */
  $effect(() => {
    if (onscreen) untrack(() => {
      revealPin.arm(followedTailAtHide);
      rafWrites.flushSync();
    });
    else untrack(() => { followedTailAtHide = !scrolledBack; });
  });

  /**
   * Every byte the emulator is given as output goes through here, so each
   * write ends outside a DEC 2026 block (see `syncFrames.ts`: xterm drops the
   * paint of a frame whose successor has opened by the time its animation
   * frame fires). Held bytes are acknowledged when they are written.
   */
  const syncFrames = createSyncFrameWriter({
    write(bytes, written) {
      if (!term || disposed) throw new Error("the terminal is closed");
      rafWrites.enqueue(bytes, written);
    },
    onError(err) {
      lifecycle?.fail(`Terminal output was not painted: ${describeError(err, "terminal")}`, true);
    },
  });

  /** The terminal is reading output from before this view; what that asked for was done, or not, back then. */
  let replaying = false;
  /** The replay is an ended session's saved output: nothing is running that xterm's replies to it could answer. */
  let endedReplaying = false;

  function paintOutput(token: PaintToken) {
    const { replay } = token;
    const termNow = term;
    if (!termNow || disposed) {
      acknowledgeOutput(token.sessionId, token.release());
      return;
    }
    try {
      // Rust parses off this thread and holds synchronized frames itself: no frame budget, no scan.
      if (termNow instanceof RustTerminal) {
        // Its events come in order: the first acknowledgement says the replay begins, the second that it is over.
        if (replay) termNow.write("", () => { replaying = true; });
        termNow.write(token.bytes, () => { if (replay) replaying = false; acknowledgeOutput(token.sessionId, token.release()); });
        return;
      }
      if (replay) {
        // What waits goes ahead of the mark, and nothing newer into the same write.
        syncFrames.flush();
        rafWrites.flushSync();
        termNow.write("", () => { replaying = true; });
      }
      unreadOutput += 1;
      syncFrames.push(token.bytes, () => {
        unreadOutput -= 1;
        // Also when the end of it, an update not closed yet, had to wait for newer output.
        if (replay) replaying = false;
        acknowledgeOutput(token.sessionId, token.release());
      });
      if (replay) rafWrites.flushSync();
    } catch (err) {
      acknowledgeOutput(token.sessionId, token.release());
      lifecycle?.fail(`Terminal output was not painted: ${describeError(err, "terminal")}`, true);
    }
  }

  /**
   * Layout moved: fit, at most once per `FIT_MIN_INTERVAL_MS`. The resize
   * observer and the first fit come here; showing a terminal and changing the
   * font go through `fits.settle()`. All of them end in `fitNow`, which is the
   * only place the emulator is resized and so the only place that decides
   * whether it may be.
   */
  function refitIfResized(cause?: ResizeCause) {
    fits.request(cause);
  }

  /**
   * Measure the box and, if the grid it holds changed, resize to it.
   *
   * A terminal with no box (a hidden tab, a collapsed dock, another
   * repository's dock, a container squeezed to nothing) is left exactly as it
   * is. Measuring it would answer with a small confident grid that is not
   * evidence of anything, and the PTY would be told it, which makes the
   * program inside repaint for a tab nobody is looking at. It is fitted once
   * when it is shown again (`reveal`, and the observer when the box returns).
   */
  /** Why the fit that is running asked for a resize; read by the emulator's `onResize`. */
  let fitCause: ResizeCause = "unknown";
  /** The emulator is being fitted to the grid its PTY is about to start at: no PTY exists to tell, and the start is told it. */
  let startingAtGrid = false;
  function fitNow(cause: ResizeCause = "unknown") {
    if (disposed || !term) return;
    fitCause = cause;
    try {
      const rendered = hasRenderedBox(container);
      // The grid is cut by the cell `fitCell` names, the same under both renderers and under any grid held.
      const proposed = rendered ? proposeGrid(term) : undefined;
      if (!proposed || !shouldRefit({ cols: term.cols, rows: term.rows }, proposed, rendered)) return;
      term.resize(proposed.cols, proposed.rows);
    } catch {
      /* container collapsed; refit when it has size again */
    } finally {
      fitCause = "unknown";
      // Every cell-size change (font, renderer swap, pixel ratio) ends in a fit, whether or not it changed the grid.
      cellSizeWatch();
    }
  }

  const fits = createFitScheduler(fitNow, {
    observedDeferMs: FIT_OBSERVER_DEFER_MS,
    // A window size change is what a window event can follow; an in-window layout change fits at once.
    viewport: () => (typeof window === "undefined" ? "" : `${window.innerWidth}x${window.innerHeight}`),
  });
  /** A cell size that moved under an unchanged grid still changes what a pane beside this one holds: say so (`onGridChange`). */
  const cellSizeWatch = createCellSizeWatch(() => term?.dimensions?.css.cell ?? null, () => onGridChange());

  function onWindowResize() {
    if (!disposed) fits.hold("window-resize", FIT_WINDOW_SETTLE_MS);
  }

  /** The grid's cell size changed under an unchanged box: a new font size. */
  function refitAfterMetricsChange(cause: ResizeCause = "font") {
    // Trailing: a slider sends a step per input event, each a new cell size, and a
    // PTY told each of them repaints a full-screen program once per step.
    fits.hold(cause, FIT_FONT_SETTLE_MS);
  }

  function launcherConfig(kind: LauncherKind): { program?: string; args?: string[] } {
    // A bare name, resolved backend-side against the same PATH repair every
    // other GitPulse spawn uses — a GUI-launched app's own PATH does not
    // contain the directories these CLIs install into.
    //
    // Only the prompt. The notification flags and the permission flags are
    // the backend's (`terminal_command::notify_flags` / `policy`), added in
    // front of these at spawn so they can never land behind Claude Code's
    // `-- <text>` and be read as prompt — and so a task attempt, which never
    // passes through here, gets the same ones.
    const prompt = takeResumePrompt();
    const args = resume
      ? resumeArgs(resume.sessionId, prompt, agentProvider(kind) ?? "claude")
      : agentPromptArgs(kind, initialPrompt) ?? [];
    return kind === "shell" ? {} : { program: kind, args };
  }
  /**
   * The first message of a resumed conversation, once: a restart of this tab
   * resumes without it, because the conversation already heard it.
   */
  let resumePrompt: string | undefined = untrack(() => resume?.prompt);
  function takeResumePrompt(): string | undefined {
    const prompt = resumePrompt;
    resumePrompt = undefined;
    return prompt;
  }
  let reopenRowPending: string | null = untrack(() => resume?.ledgerRowId ?? null);
  function takeReopenRowId(): string | null {
    const rowId = reopenRowPending;
    reopenRowPending = null;
    return rowId;
  }

  /**
   * The mode this tab will start in, decided here rather than in the backend
   * because the reader has to be told — and, for bypass, asked — before
   * anything spawns.
   *
   * A task run is excluded: its permission mode was chosen in the handoff
   * form for that run, and a host-wide default must not quietly re-decide it.
   */
  function resolvePermissionMode(): PermissionMode | null {
    if (taskRunId) return null;
    // Nothing starts: the process already runs under the mode it started with.
    if (attachSessionId) return null;
    // A resumed conversation continues the attempt, so it keeps that
    // attempt's mode rather than taking the host-wide default.
    if (resume) return resume.mode;
    if (initialPermissionMode) return initialPermissionMode;
    const view = agentDefaults();
    return effectiveMode(view.defaults, launcher, view.launchers);
  }

  /**
   * The Claude Code conversation this tab's process runs, when it is one
   * GitPulse can name: a fresh launch carries a `--session-id` GitPulse chose,
   * a resumed one the id it resumes. Null for a shell, a task attempt (whose
   * id the backend assigns) and a `--continue` launch.
   */
  let hostedId: string | null = null;
  /**
   * The process running `hostedId` has started and not been seen to end. A
   * view going away while it runs leaves the record (the process is kept, and
   * the next tab to show it finds the record by its PTY).
   */
  let hostedLive = false;
  /**
   * Why a conversation a signal ended is not offered: its transcript is not
   * there, or could not be checked. Shown in place of Resume.
   */
  let transcriptNote = $state<string | null>(null);
  /** Set to relaunch the conversation a signal ended; consumed by the next spawn. */
  let resumeOverride: string | null = null;
  /** Newly minted session UUID once a `--fork-session` launch succeeds; subsequent restarts resume it instead of re-forking. */
  let forkedId: string | null = null;
  /** The conversation a signal ended in this tab, which Resume relaunches. */
  let resumeOffer = $state<string | null>(null);
  /** The dead PTY the offer was registered under for an incident's "Resume N". */
  let offerTerminal: string | null = null;

  function withdrawOffer() {
    if (offerTerminal) resumers.unregister(offerTerminal);
    offerTerminal = null;
    resumeOffer = null;
    transcriptNote = null;
  }

  /**
   * What the end of this tab's process does to its conversation's record
   * (`settleConversation`, the one decision every place that sees the end
   * shares). An end from outside keeps the record and, once Claude Code's
   * transcript of it is found, offers Resume here and to an incident's
   * "Resume N". Absent offers nothing; Unknown says it could not check.
   */
  function settleHosted(end: ExitFacts | "closed", terminalId: string | null) {
    const conversation = hostedId;
    hostedLive = false;
    firstCommand.cancel();
    if (!conversation) {
      const fallback = !taskRunId && launcher === "agy"
        ? unindexedExitOffer("agy", null, end)
        : null;
      if (fallback && terminalId) {
        resumeOffer = fallback;
        offerTerminal = terminalId;
        resumers.register(terminalId, resumeEnded);
      }
      return;
    }
    if (!settleConversation(hostedClaude, conversation, end) || !terminalId) return;
    void checkTranscripts([conversation]).then((answers) => {
      // A restart, a new process or this view going away while the check ran:
      // the offer belongs to a session that is no longer this tab's.
      if (disposed || hostedId !== conversation || nativeSessionId !== terminalId || hostedLive) return;
      const answer = answers.get(conversation) ?? { state: "unknown" as const, reason: "no answer" };
      if (answer.state === "absent") hostedClaude.forget(conversation);
      const resolved = resolveTranscriptAnswer(hostedClaude, conversation, agentProvider(launcher) ?? "claude", answer);
      if (resolved.offer) {
        resumeOffer = resolved.offer;
        offerTerminal = terminalId;
        resumers.register(terminalId, resumeEnded);
      } else {
        transcriptNote = resolved.note;
      }
    });
  }

  /**
   * Relaunches the conversation a signal ended, in this tab: the same
   * directory and permission mode (this tab's own, read once at mount), by
   * the same `--resume <id>` launch a resumed attempt uses.
   */
  async function resumeEnded(): Promise<ResumeOutcome> {
    const id = resumeOffer;
    if (!id || disposed || !lifecycle) return "failed";
    if (runnerAdopted && attachPending === null) { warning = RUNNER_NO_RESTART; return "failed"; }
    endedHydrator.clearForRestart(tabId);
    endedExitBanner = null;
    withdrawOffer();
    resumeOverride = id;
    return lifecycle.restart();
  }

  /** The session this tab is still to take over, until its first start. */
  let attachPending: string | null = untrack(() => attachSessionId ?? null);
  /** That session's acknowledgement, when its output is already bound on the bus (`attachSpawned`). */
  let attachSpawnedPending: TerminalSpawned | null = untrack(() => attachSpawned ?? null);
  /**
   * Whether this tab shows a session a remote runner started: handed over with
   * `attachSpawned` (set for nothing else), or, after a reload or from
   * Sessions, known by its id (`runnerSessions`). Such a tab has no restart: the only start this
   * view can make is a local `cmd_terminal_spawn` in `workPath`, which would
   * run a local agent under the runner's title. Reconnecting opens a new tab:
   * the runners panel's, or `reconnectRunner` below in this one's place.
   */
  const runnerAdopted = untrack(() => Boolean(attachSpawned) || isRunnerSession(attachSessionId));
  /** The runner session this tab shows, when the hand-over named it. */
  const runnerSessionId = untrack(() => (runnerAdopted ? runnerSessionIdFor(attachSessionId) : null));
  const RUNNER_NO_RESTART = runnerSessionId
    ? "This tab showed a remote runner session, so it is not restarted here. Use Reconnect once it has ended."
    : "This tab showed a remote runner session, so it is not restarted here. Reconnect it from Remote SSH Runners in Fleet.";
  /** Nothing is attached here any more; a lost chunk or a failed close is an error with the session still held. */
  let runnerDetached = $state(false);
  let runnerReconnecting = $state(false);

  /** Attaches to the runner's session again, in a new tab that takes this one's place. Never starts an agent. */
  async function reconnectRunner() {
    if (!runnerSessionId || !runnerDetached || runnerReconnecting) return;
    runnerReconnecting = true;
    warning = null;
    try {
      await reconnectRunnerTab({
        runnerSessionId,
        reconnect: reconnectRunnerSession,
        open: (terminal) => terminalLaunchRequests.requestAttach(repoPath, { terminal, launcher, runnerSessionId, replacesTabId: tabId }),
        describe: (cause) => describeError(cause, "terminal"),
      });
    } catch (cause: unknown) {
      warning = describeError(cause, "terminal");
    } finally {
      runnerReconnecting = false;
    }
  }

  /**
   * Runs a command that starts or takes over a session with that session's
   * own output channel, opened first so nothing it prints before the id comes
   * back is missed, and tells the bus whose channel it is once the id is known.
   */
  async function withOutput(run: (channel: object) => Promise<TerminalSpawned>): Promise<TerminalSpawned> {
    const output = ptyBus.openOutput();
    try {
      const spawned = await run(output.channel);
      output.bind(spawned.id);
      return spawned;
    } catch (error) {
      output.release();
      throw error;
    }
  }

  function createLifecycle() {
    return createSessionLifecycle({
      key: tabId, repoPath, ...(checkout ? { checkout } : {}), label: tabLauncherLabel({ launcher, customLauncher }), launcher, customLauncher: Boolean(customLauncher), bus: ptyBus, registry: terminalSessions,
      renderer: () => renderer,
      singleAttempt: !!taskRunId,
      adopting: () => !taskRunId && attachPending !== null,
      reveal: revealSelf,
      confirmClose: confirmCloseSelf,
      title,
      ...(parentSessionId ? { parentSessionId } : {}),
      ...(childAlias ? { childAlias } : {}),
      taskRunId,
      continuesRunId: resume?.runId,
      transport: {
        spawn: () => {
          // A tab hidden before its shell starts measures as NaN; NaN becomes
          // `null` on the wire and the backend's u16 refuses the spawn.
          const boxed = hasRenderedBox(container);
          const { rows, cols } = spawnGridSize(term ? proposeGrid(term) : undefined, boxed);
          // This grid supersedes a size queued while the lifecycle had no process: sent after the start, it
          // would leave the PTY at a grid the emulator has already left. Only a pane with a box is fitted to
          // it; a hidden start measures the 24x80 fallback while the emulator keeps the grid it was last
          // fitted to, so the queued size IS the emulator's grid and must still be sent.
          if (boxed) lifecycle?.startedAt(rows, cols);
          // The emulator holds the grid the PTY is started or taken over at. A pane warmed hidden is laid out
          // but unattended, so the renderer it took for this measurement (WebGL floors the cell, DOM does not)
          // never refitted it; the replay was then parsed at the old grid and reflowed on the first visible frame.
          // The start is told that grid; queueing it as a resize would send the PTY, once it exists, the size it began at.
          if (term && boxed && (term.cols !== cols || term.rows !== rows)) {
            startingAtGrid = true;
            try { fitNow("spawn"); } finally { startingAtGrid = false; }
          }
          const cfg = launcherConfig(launcher);
          // Once: a later restart of this tab starts a fresh process the
          // ordinary way, because the session it took over has ended.
          const attachTo = attachPending;
          attachPending = null;
          const adopted = attachTo && attachSpawnedPending?.id === attachTo ? attachSpawnedPending : null;
          attachSpawnedPending = null;
          // Whatever asked (Restart, Try again, Resume): past its first
          // start, a runner's tab would start a local process.
          if (runnerAdopted && !attachTo) return Promise.reject(new Error(RUNNER_NO_RESTART));
          const hadResumeOverride = resumeOverride !== null;
          const resumeId = resumeOverride ?? forkedId ?? resume?.sessionId ?? null;
          resumeOverride = null;
          const reopenRowId = attachTo || hadResumeOverride ? null : takeReopenRowId();
          const fork = Boolean(!hadResumeOverride && !forkedId && !attachTo && resume?.fork && resumeId);
          let spawnResume: TerminalResume | null = null;
          hostedId = null;
          // A conversation GitPulse can name is one it can resume. A fresh
          // Claude launch is given an id and a resumed one keeps its own; a
          // takeover keeps whatever is on record for its PTY and records
          // nothing (`conversationForStart`). A task attempt's run id is its
          // session id, assigned by the backend.
          const provider = agentProvider(launcher);
          if (provider && !taskRunId) {
            const decided = conversationForStart(hostedClaude, {
              attach: attachTo, resumeId, args: cfg.args,
              fork,
              record: { repoPath: workPath, startDir: startDir ?? null, mode: permissionMode, startedAt: Date.now(), provider },
              provider,
            });
            cfg.args = decided.args;
            hostedId = decided.sessionId;
            spawnResume = decided.resume;
            // Only for the reopen the person confirmed, not a later restart.
            if (spawnResume && reopenRowId && resume?.acknowledgeUncertain) {
              spawnResume = { ...spawnResume, acknowledge_uncertain: true };
            }
          }
          if (adopted) {
            // Its output is already bound to its id, and the host refuses an
            // attach for a session a view holds. It was started at a size its
            // starter guessed, so this pane's grid is sent once it is running.
            if (boxed) lifecycle?.resize(rows, cols, "spawn");
            return Promise.resolve(adopted);
          }
          if (attachTo) {
            return withOutput((onOutput) => invoke<TerminalSpawned>("cmd_terminal_attach", { sessionId: attachTo, rows, cols, onOutput }));
          }
          if (taskRunId) return withOutput((onOutput) => invoke<TerminalSpawned>("cmd_workbench_launch_terminal", {
            input: JSON.stringify({ id: taskRunId, expected_revision: 1, rows, cols }),
            onOutput,
          }));
          return withOutput((onOutput) => invoke<TerminalSpawned>("cmd_terminal_spawn", {
            repoPath: workPath, rows, cols,
            program: cfg.program, args: cfg.args,
            startDir: startDir ?? null,
            permissionMode,
            // Sent only for the mode that needs it. The backend refuses an
            // acknowledgement attached to any other mode, so a bug that sent
            // this unconditionally would fail on the next ordinary launch
            // rather than wait to matter.
            acknowledged: requiresAcknowledgement(permissionMode) ? acknowledgedBypass : false,
            resume: spawnResume,
            sessionId: !spawnResume || spawnResume.fork ? hostedId : null,
            reopenRowId,
            purpose: purpose ?? null,
            prompt: initialPrompt ?? null,
            overrideConflicts: overridePreflightConflicts,
            customLauncherId: customLauncher?.id ?? null,
            kickoffId: kickoffId ?? null,
            onOutput,
          }));
        },
        write: (sessionId, data, binary) => invoke("cmd_terminal_write", { sessionId, data, binary }),
        resize: (sessionId, rows, cols) => invoke("cmd_terminal_resize", { sessionId, rows, cols }),
        kill: async (sessionId, origin) => settleKill(sessionId, await invoke<KillOutcome>("cmd_terminal_kill", origin ? { sessionId, origin } : { sessionId })),
        detach: (sessionId) => invoke<boolean>("cmd_terminal_detach", { sessionId }),
      },
      // Only a plain shell positively at its prompt may end with its view.
      // An agent, a running job, or a context that cannot be read is kept.
      idle: async (sessionId) => {
        // A saved launcher is the terminal's own process, so the host sees no
        // job under it and would report a working agent as an idle shell.
        if (launcher !== "shell" || customLauncher) return false;
        // Taken over from Sessions, a saved launcher's tab says only `shell`.
        if (attachSessionId && !isShellProgram(shellPath)) return false;
        const context = parseTerminalContext(await invoke<unknown>("cmd_terminal_context", { sessionId }));
        // `busy` is only the foreground; a `cmd &` or a `^Z`'d editor is a job too.
        return context !== null && isProvablyIdle(context);
      },
      // Listed in Sessions, where it can be shown again or stopped. Looked up
      // while this tab still holds the slot, which it then hands over.
      keep: async (sessionId) => {
        const raw = await invoke<unknown>("cmd_terminal_sessions");
        const listing = Array.isArray(raw) ? raw.map(parseListing).find((row) => row?.id === sessionId) ?? null : null;
        if (!listing) return null;
        const family = await listingFamily(listing, (repo) => repoStore.familyOf(repo));
        return (slot) => keepDetached({ ...listing, detached: true }, slot, { family });
      },
      hooks: {
        state(status, message) {
          spawning = status === "starting";
          if (spawning) {
            endedHydrator.clearForRestart(tabId);
            endedReleased = false;
            endedReplayed = false;
            endedTrimmed = false;
            endedRelease += 1;
            endedExitBanner = null;
            trustNeeded = null;
            preflightBlocked = false;
            withdrawOffer();
            osc7501Origin.onStatus(null);
            osc52Gate.discardHeld();
            devServerUrl = null;
            devServer.reset();
            portGate.reset();
            startedAt = performance.now();
            dismissedDevServerUrl = null;
            agentArtifactDir = null;
            stopAgentMeta?.();
            stopAgentMeta = null;
          }
          exited = status === "exited";
          runnerDetached = exited || (status === "error" && !lifecycle?.isCurrent(nativeSessionId));
          if (exited) {
            // A server the session ran ended with it; nothing is left to preview.
            devServer.reset();
            devServerUrl = null;
          }
          if (exited) osc7501Origin.onStatus(null);
          error = status === "error" ? message ?? "Terminal failed" : null;
          if (status === "starting") startWatch.starting();
          else if (status === "running") startWatch.running();
          else startWatch.stop();
          onStatus(status);
          if (taskRunId) reportAttemptStart(taskRunId, status, message);
        },
        started(spawned) {
          overridePreflightConflicts = false;
          preflightBlocked = false;
          shellPath = spawned.shell;
          onIsolation(spawned.isolation ?? null);
          // The backend's own id for this PTY, which is what a notification is
          // keyed by. The tab id is a renderer invention and means nothing to
          // the notifier.
          // A restart is a new process with a new id. The old id is dead, and
          // left behind it pushes the live one out of the bounded report.
          if (nativeSessionId && nativeSessionId !== spawned.id) { terminalAttendance.forget(nativeSessionId); sessionActivity.forget(nativeSessionId); }
          nativeSessionId = spawned.id;
          // This session can now be told what a child of it would be shown at.
          onGridChange();
          activePtyId = spawned.id;
          boundRunThreadId = null;
          const startupCmd = takeInitialCommand();
          if (startupCmd) {
            firstCommand.hold(startupCmd, spawned.shell);
          }
          if (hostedId) {
            hostedClaude.bind(hostedId, spawned.id);
            hostedLive = true;
            if (resume?.fork && !forkedId) forkedId = hostedId;
          }
          const rememberedMeta = hostedClaude.byTerminal(spawned.id);
          if (rememberedMeta?.artifactDir) {
            agentArtifactDir = rememberedMeta.artifactDir;
          }
          stopAgentMeta?.();
          stopAgentMeta = agentEvents.subscribeAgentMeta(spawned.id, (meta) => {
            if (disposed || nativeSessionId !== spawned.id) return;
            if (meta.artifact_dir) agentArtifactDir = meta.artifact_dir;
            const provider = agentProvider(launcher);
            if (provider && !taskRunId) {
              const bound = hostedClaude.bindAgentMeta({
                terminalId: spawned.id,
                sessionId: meta.conversation_id,
                provider: meta.agent === "agy" ? "agy" : provider,
                repoPath: workPath,
                startDir: startDir ?? null,
                mode: permissionMode,
                artifactDir: meta.artifact_dir ?? null,
              });
              if (bound) {
                hostedId = bound.sessionId;
                hostedLive = true;
              }
            }
          });
          terminalAttendance.report(nativeSessionId, onscreen);
          startedIn = spawned.cwd;
          // A session taken over after a reload was already recorded as
          // started, by the page that started it.
          if (spawned.id !== attachSessionId) harnessStore.recordAction({
            repoPath,
            kind: "terminal-session",
            label: `${tabLauncherLabel({ launcher, customLauncher })} started in ${spawned.cwd} (${spawned.shell}) — not gate-checked`,
            ok: true,
          });
          // Not while the user is typing somewhere else — a rename field, a
          // search box. The shell can wait for focus; their word cannot.
          if (active && !isEditingElsewhere(document.activeElement, container)) reveal();
        },
        output(bytes, sessionId, replay) {
          startWatch.output(bytes.length);
          const decision = planTerminalOutput(credit, bytes, sessionId, {
            terminal: term !== null && !disposed,
            disposed,
            replay,
          });
          if (decision.action === "ack") {
            acknowledgeOutput(sessionId, decision.bytes);
            if (decision.failure) lifecycle?.fail(decision.failure, true);
          } else if (decision.action === "overflow") {
            for (const owed of decision.owed) acknowledgeOutput(owed.sessionId, owed.bytes);
            lifecycle?.fail(decision.failure, true);
          }
          if (!disposed) {
            if (
              onscreen && !devServerUrl && $hostPlatform.browser_sessions &&
              bytes.length > 0 && bytes.length <= SERVER_URL_SCAN_MAX_BYTES && chunkMayHoldUrlScheme(bytes)
            ) portGate.hint(Date.now());
            // What a taken-over session printed before this view arrived is history,
            // not a server announcing itself now.
            const readyUrl = replay
              ? null
              : scanChunkForServerUrl(
                  bytes,
                  { browserSessions: $hostPlatform.browser_sessions, onscreen, devServerUrl },
                  outputTextDecoder,
                );
            // Only a hint: the chip waits for the radar to find the port listening,
            // asked at once rather than at the radar's next backed-off tick.
            if (readyUrl) {
              devServer.hint(readyUrl);
              askDevServerRadar();
            }
            // What a taken-over session printed before this view arrived is history.
            if (!replay) {
              sessionActivity.output(sessionId);
              if (!active) onActivity();
            }
          }
          // Last: the Rust engine takes the buffer with it, and it is read above.
          if (decision.action === "paint") paintOutput(decision.token);
        },
        exit(event) {
          stopAgentMeta?.();
          stopAgentMeta = null;
          agentEvents.forgetAgentMeta(event.id);
          // GitPulse's own Close does reach here when its exit event lands
          // before the close is acknowledged, and it says so
          // (`ended_by_gitpulse`): only a signal from outside leaves a
          // conversation to offer back, and only one Claude Code saved.
          settleHosted(event, event.id);
          const why = event.error || event.signal || (event.exit_code === null ? "exited" : `exit ${event.exit_code}`);
          endedExitBanner = formatSessionClosedBanner(why);
          syncFrames.flush();
          rafWrites.flushSync();
          term?.writeln(`\r\n\u001b[2m${endedExitBanner}\u001b[0m`);
        },
        // The close was acknowledged; its exit event may not come at all.
        closed() { settleHosted("closed", null); },
        reset() {
          endedHydrator.clearForRestart(tabId);
          endedExitBanner = null;
          return new Promise<void>((resolve) => {
            if (!term || disposed) { resolve(); return; }
            syncFrames.flush();
            rafWrites.flushSync();
            term.write("", () => {
              if (!disposed) { commandDecorations.clear(); commandBlocks.clear(); hasCompletedBlock = false; activeOsc7Path = null; activeCwdSubdir = startDir ?? null; term?.reset(); syncFrames.reset(); warning = null; searchKey = null; }
              resolve();
            });
          });
        },
        warning(message) { warning = message; },
        slow(message) { slowInput = message; },
        // CAN aborts any escape, OSC or DCS sequence the gap cut short, and
        // does nothing at all on the ground state. Queued behind what was
        // painted, ahead of what the resumed stream sends.
        skipped() {
          if (!term || disposed) return;
          syncFrames.flush();
          rafWrites.flushSync();
          if (term instanceof RustTerminal) term.write(CAN.slice());
          else syncFrames.push(CAN, () => {});
        },
        admitted() { onAdmitted?.(); },
        refused(message) { return onRefused?.(message) ?? false; },
        trustRefused(path) { trustNeeded = path ?? repoPath; },
        preflightRefused() { preflightBlocked = true; },
      },
    });
  }

  /**
   * Tells the attempt's row what became of its start. This tab is usually
   * hidden (a launch starts the agent out of sight), so a spawn the host
   * refused — the CLI missing or too old, a bad argument — was said only in
   * here, and the failed start then released its registry slot, leaving the
   * Agents pane to say a quiet "not connected". Only a failure before this
   * tab ever had a process counts as a failed start; a later one is a live
   * session's problem, which the pane already shows from the registry.
   *
   * A failed start is one whose registry slot is gone once the lifecycle
   * has finished with it (it releases the slot right after this hook). A
   * spawn still pending past its watchdog also reports an error, but keeps
   * its slot and may yet start, so it is not one.
   */
  function reportAttemptStart(runId: string, status: "starting" | "running" | "exited" | "error", message?: string) {
    if (status === "running") noteAttempt(runId, "running", `${launcherLabel(launcher)} is running.`);
    else if (status === "starting") noteAttempt(runId, "starting", `Starting ${launcherLabel(launcher)}…`);
    else if (status === "error" && !nativeSessionId) {
      // The lifecycle stringifies the rejection; its "Error: " says nothing.
      const cause = (message ?? "").replace(/^Error:\s*/, "").trim() || "Couldn't start the terminal.";
      queueMicrotask(() => {
        if (nativeSessionId || get(terminalSessions).some((record) => record.key === tabId)) return;
        noteAttempt(runId, "failed", cause);
      });
    }
  }

  async function spawnPty() { await lifecycle?.start(); }

  /** Agreed to for this tab. The stored preference is untouched. */
  async function acknowledgeBypass() {
    acknowledgedBypass = true;
    awaitingAcknowledgement = false;
    void spawnPty();
    await handBackFocus();
  }

  /**
   * The prompt's button is gone once either answer lands, and the stored
   * restore target would be the xterm textarea — so focus goes to the grid
   * explicitly, and only for the tab being looked at.
   */
  async function handBackFocus() {
    await tick();
    if (active) term?.focus();
  }

  /**
   * Declining starts the session at "ask every time" rather than not at all.
   *
   * A reader who opened a terminal wants a terminal; the thing they declined
   * was the authority, not the session. Narrowing is always safe — the
   * backend accepts any mode without an acknowledgement except bypass — and
   * the stored default is left alone, because this is one launch and not a
   * change of mind about every future one.
   */
  async function declineBypass() {
    permissionMode = "ask";
    acknowledgedBypass = false;
    awaitingAcknowledgement = false;
    void spawnPty();
    await handBackFocus();
  }

  export function restart() {
    // Refuse before the lifecycle closes the live session and clears its
    // output: the spawn guard alone would leave the tab disconnected.
    if (runnerAdopted && attachPending === null) { warning = RUNNER_NO_RESTART; return; }
    endedHydrator.clearForRestart(tabId);
    endedExitBanner = null;
    exitCopyMode();
    void lifecycle?.restart();
  }

  /** Asks the person to trust the refused checkout, then starts again; a decline leaves the row as it was. */
  async function trustAndRestart() {
    const wanted = trustNeeded;
    if (!wanted) return;
    try {
      if (await requestRepositoryTrust(wanted, "Trust Repository")) restart();
    } catch (cause: unknown) {
      error = describeError(cause, "terminal");
    }
  }

  /**
   * The user's Close: ends the process. Called before the tab is dropped, so
   * the unmount that follows has nothing left to keep. Rejects when the
   * process could not be stopped; the tab then stays, with its retry.
   */
  export async function close(origin?: import("../terminal/killOrigin").KillOrigin): Promise<void> { await lifecycle?.close(origin); }

  /**
   * The attempt this tab belongs to: its own, or the one a resumed
   * conversation continues. Its task lists both, so both link back to it.
   */
  const linkedRunId = $derived(taskRunId ?? resume?.runId ?? null);
  const startingLabel = $derived(`Starting ${tabLauncherLabel({ launcher, customLauncher })}…`);
  const endedLabel = $derived(resumeOffer ? "This session was ended by a signal." : "This session ended.");
  const startNoticeLabel = $derived(startNotice ? startNoticeText(startNotice, tabLauncherLabel({ launcher, customLauncher })) : "");
  /** What the always-mounted live region says: spawning wins, as it does in the status row. */
  const statusAnnouncement = $derived(spawning ? startingLabel : !error && exited ? endedLabel : error ? "" : startNoticeLabel);

  /** Opens the task this tab's attempt belongs to, where a new attempt starts. */
  async function openOwnTask() {
    if (!linkedRunId) return;
    try {
      await openTaskForRun(linkedRunId);
    } catch (cause) {
      toastStore.error(`This attempt's task couldn't be opened: ${describeError(cause, "terminal")}`);
    }
  }

  export async function copySelection() {
    const text = normalizeSelectedText(term?.getSelection() ?? "");
    if (!text) warning = "Select terminal text to copy.";
    else await copyAndFlash(text, "Copied", "Couldn't copy terminal selection.");
  }

  /**
   * Rows `from..to` of the main screen can be read at once afterwards. xterm's
   * always can; the Rust engine's live on its own thread and are fetched.
   */
  async function rowsReady(from?: number, to?: number, which: "active" | "normal" = "normal") {
    if (term instanceof RustTerminal) await term.load(from, to, which);
  }

  export async function readRetainedOutput(): Promise<string> {
    await rowsReady(undefined, undefined, "active");
    return retainedOutput();
  }

  function retainedOutput(): string {
    const buffer = term?.buffer.active;
    if (!buffer) return "";
    const lines: string[] = [];
    for (let i = 0; i < buffer.length; i++) {
      const line = buffer.getLine(i);
      const next = buffer.getLine(i + 1);
      lines.push((line?.translateToString(!next?.isWrapped) ?? "") + (next?.isWrapped ? "" : "\n"));
    }
    return lines.join("").trimEnd();
  }

  export async function copyOutput() {
    await copyAndFlash(await readRetainedOutput(), "Copied output", "Couldn't copy retained terminal output.");
  }

  export async function copyAsMarkdown(): Promise<boolean> {
    if (term?.hasSelection()) {
      const sel = normalizeSelectedText(term.getSelection());
      if (sel) {
        const md = formatTerminalMarkdownBlock({
          text: sel,
          cwd: activeCwdSubdir,
        });
        return copyAndFlash(md, "Copied Markdown", "Couldn't copy terminal Markdown.");
      }
    }
    const last = await readLastCommandOutput();
    if (last) {
      const md = formatTerminalMarkdownBlock({
        command: last.command,
        text: last.output,
        exitCode: last.exitCode,
        cwd: activeCwdSubdir,
      });
      return copyAndFlash(md, "Copied Markdown", "Couldn't copy terminal Markdown.");
    }
    const all = normalizeSelectedText(await readRetainedOutput());
    if (!all) {
      warning = "No terminal output to copy as Markdown.";
      return false;
    }
    return copyAndFlash(
      formatTerminalMarkdownBlock({ text: all, cwd: activeCwdSubdir }),
      "Copied Markdown",
      "Couldn't copy terminal Markdown.",
    );
  }

  export async function copyLastCommand(): Promise<boolean> {
    const cmd = (await readLastCommandOutput())?.command?.trim() ?? "";
    if (!cmd) {
      warning = "No completed shell command recorded yet.";
      return false;
    }
    return copyAndFlash(cmd, "Copied command", "Couldn't copy shell command.");
  }

  export function selectLastCommandOutput(): boolean {
    if (!term) return false;
    const block = commandBlocks.lastCompletedBlock();
    if (!block || block.outputStartLine === null) {
      warning = "No completed shell command recorded yet.";
      return false;
    }
    // `outputStartLine` is the command's last row; its output begins below it, if it printed any.
    const below = (block.outputEndLine ?? 0) > block.outputStartLine ? 1 : 0;
    const start = Math.max(0, block.outputStartLine + below);
    const end = Math.max(start, block.outputEndLine ?? start);
    term.selectLines(start, end);
    hasActiveSelection = term.hasSelection();
    term.scrollToLine(start);
    return hasActiveSelection;
  }

  // Keyboard copy mode. It draws its own marks: the Rust engine cannot select a
  // range of cells, and one drawing serves both engines.
  let copyMode = $state<CopyModeState>(INACTIVE_COPY_MODE);
  let copyModeScreen: "normal" | "alternate" = "normal";
  // xterm has no count of dropped rows; a marker on a kept row moves by as many.
  let copyModeMarker: ReturnType<XTerm["registerMarker"]> | undefined;
  let copyModeMarkerRow = 0;
  let copyModeDropped = 0;
  let copyModeOverlay = $state<{ left: number; top: number; cellW: number; cellH: number; marks: CopyModeMark[] } | null>(null);

  function copyModeViewport(): CopyModeViewport | null {
    if (!term) return null;
    return {
      totalRows: Math.max(1, term.buffer.active.length),
      cols: Math.max(1, term.cols),
      visibleRows: Math.max(1, term.rows),
    };
  }

  /** Rows dropped from a full scrollback so far; null when that can no longer be told. */
  function copyModeDroppedRows(): number | null {
    if (term instanceof RustTerminal) return term.evictedRows;
    if (!copyModeMarker) return 0;
    return copyModeMarker.isDisposed ? null : copyModeMarkerRow - copyModeMarker.line;
  }

  /** Keeps the marks on the text they were put on. Ends the mode when that text is gone. */
  function followCopyModeRows() {
    const dropped = copyModeDroppedRows();
    // A program that switched screens put other text under the marks.
    if (dropped === null || term?.buffer.active.type !== copyModeScreen) {
      exitCopyMode();
      return;
    }
    copyMode = dropCopyModeRows(copyMode, dropped - copyModeDropped);
    copyModeDropped = dropped;
    if (!copyMode.active) exitCopyMode();
  }

  function drawCopyMode() {
    if (copyMode.active) followCopyModeRows();
    const screen = container?.querySelector(".xterm-screen");
    const cell = term?.dimensions?.css.cell;
    const frame = container?.parentElement;
    if (!copyMode.active || !term || !screen || !cell || !frame) {
      copyModeOverlay = null;
      return;
    }
    const origin = frame.getBoundingClientRect();
    const at = screen.getBoundingClientRect();
    copyModeOverlay = {
      left: at.left - origin.left,
      top: at.top - origin.top,
      cellW: cell.width,
      cellH: cell.height,
      marks: copyModeMarks(copyMode, term.cols, term.buffer.active.viewportY, term.rows),
    };
  }

  function showCopyCursor() {
    if (!term) return;
    const top = term.buffer.active.viewportY;
    const { row } = copyMode.cursor;
    if (row < top || row >= top + term.rows) {
      // The reader's move, so the view is not pinned back to the tail.
      revealPin.gesture();
      term.scrollToLine(row < top ? row : Math.max(0, row - term.rows + 1));
    }
    drawCopyMode();
  }

  /** Whether copy mode is on after the toggle. */
  export function toggleCopyMode(): boolean {
    if (copyMode.active) {
      exitCopyMode();
      return false;
    }
    const viewport = copyModeViewport();
    if (!term || !viewport) return false;
    const buffer = term.buffer.active;
    copyModeScreen = buffer.type;
    copyModeMarker = term instanceof RustTerminal ? undefined : term.registerMarker(-buffer.cursorY);
    copyModeMarkerRow = copyModeMarker?.line ?? 0;
    copyModeDropped = copyModeDroppedRows() ?? 0;
    copyMode = enterCopyMode({ row: buffer.baseY + buffer.cursorY, col: buffer.cursorX }, viewport);
    showCopyCursor();
    term.focus();
    return true;
  }

  function exitCopyMode() {
    copyMode = INACTIVE_COPY_MODE;
    copyModeOverlay = null;
    copyModeMarker?.dispose();
    copyModeMarker = undefined;
  }

  async function yankCopyMode(range: CopyModeRange) {
    const from = term;
    if (!from) return;
    const evicted = () => (from instanceof RustTerminal ? from.evictedRows : 0);
    const before = evicted();
    await rowsReady(range.startRow, range.endRow + 1, "active");
    if (disposed || term !== from) return;
    // Rows that dropped out while these were read.
    const moved = evicted() - before;
    const rows = linkBuffer(from);
    const text = extractCopyModeText(range, (row) => (row < moved ? null : rows.row(row - moved + 1)));
    if (text === null) {
      warning = "Couldn't copy: some of the selected rows are no longer available.";
      return;
    }
    await copyAndFlash(text, "Copied from copy mode", "Couldn't copy selection.");
  }

  /** True when copy mode took the key. */
  function copyModeKey(event: KeyboardEvent): boolean {
    const viewport = copyModeViewport();
    if (!viewport) return false;
    followCopyModeRows();
    if (!copyMode.active) return true;
    const action = handleCopyModeKey(copyMode, event, viewport);
    if (action.type === "noop") return false;
    copyMode = action.state;
    if (action.type === "update") showCopyCursor();
    else exitCopyMode();
    if (action.type === "yank") void yankCopyMode(action.range);
    return true;
  }

  /**
   * Input to the terminal while copy mode is on. Nothing typed reaches the
   * program: app chords still run, and the rest moves the cursor or is dropped.
   */
  function captureCopyModeInput(event: Event) {
    const swallow = () => {
      event.preventDefault();
      event.stopPropagation();
    };
    if (event instanceof KeyboardEvent) {
      if (event.type === "keyup" || ["Shift", "Control", "Alt", "Meta"].includes(event.key)) return;
      if (event.type === "keydown") {
        if (onChord(event) || handleViewChord(event) || copyModeKey(event)) swallow();
        // Other modified chords go on to the window's shortcuts; the emulator refuses them.
        else if (!event.metaKey && !event.ctrlKey && !event.altKey) swallow();
        return;
      }
    } else if (event.target instanceof HTMLTextAreaElement) {
      event.target.value = "";
    }
    swallow();
  }

  export async function sendSelectionOrLastOutputToAgent(): Promise<boolean> {
    if (!onSendToAgent) return false;
    if (term?.hasSelection()) {
      const formatted = formatSelectionForAgent({
        text: term.getSelection(),
        cwd: activeCwdSubdir,
      });
      if (formatted) {
        onSendToAgent(formatted);
        warning = null;
        return true;
      }
    }
    const last = await readLastCommandOutput();
    if (last && (last.command || last.output)) {
      const formatted =
        last.exitCode !== null && last.exitCode !== 0
          ? formatFailedCommandForAgent({
              command: last.command ?? "",
              exitCode: last.exitCode,
              durationMs: null,
              output: last.output,
              cwd: activeCwdSubdir,
            })
          : formatTerminalMarkdownBlock({
              command: last.command,
              text: last.output,
              exitCode: last.exitCode,
              cwd: activeCwdSubdir,
            });
      onSendToAgent(`${formatted}\n`);
      warning = null;
      return true;
    }
    warning = "Select terminal text or run a command first.";
    return false;
  }

  /** Text read from the screen is never run: it is put on the new shell's command line, or refused with the reason. */
  export async function insertSelectionOrLastCommandInNewShell(): Promise<boolean> {
    if (!onInsertInNewShell) return false;
    const selected = term?.hasSelection() ? normalizeSelectedText(term.getSelection()) : null;
    const last = selected === null ? await readLastCommandOutput() : null;
    const plan = planCommandInsert(selected ?? last?.command ?? "", last?.commandCut);
    if ("refused" in plan) {
      warning = plan.refused;
      return false;
    }
    onInsertInNewShell(plan.text, activeCwdSubdir);
    return true;
  }

  interface LastCommandOutput {
    output: string;
    exitCode: number | null;
    command?: string;
    /** Some of the command could not be read. */
    commandCut?: boolean;
    outputStartLine?: number;
    outputEndLine?: number;
  }

  export async function readLastCommandOutput(): Promise<LastCommandOutput | null> {
    const block = commandBlocks.lastCompletedBlock();
    if (block) await rowsReady(block.promptLine, (block.outputEndLine ?? block.promptLine) + 1);
    return lastCommandOutput();
  }

  function lastCommandOutput(): LastCommandOutput | null {
    const buffer = term?.buffer.normal;
    if (!buffer) return null;
    const block = commandBlocks.lastCompletedBlock();
    if (!block) return null;
    const output = normalizeSelectedText(extractBlockOutput(buffer, block));
    const { command, cut } = readBlockCommand(buffer, block);
    return {
      output,
      exitCode: block.exitCode,
      command: command || undefined,
      commandCut: cut,
      outputStartLine: block.outputStartLine ?? undefined,
      outputEndLine: block.outputEndLine ?? undefined,
    };
  }

  export async function copyLastCommandOutput(): Promise<boolean> {
    const last = await readLastCommandOutput();
    if (!last || !last.output.trim()) {
      warning = "No completed command output recorded yet.";
      return false;
    }
    return copyAndFlash(last.output, "Copied command output", "Couldn't copy the last command output.");
  }

  // The menu acts on this terminal: with another one on the screen, by whoever's hand, it goes or does not come.
  $effect(() => {
    if (onscreen) return;
    contextMenuAsked += 1;
    contextMenu = null;
    contextHtmlTarget = null;
    contextSvgTarget = null;
  });
  const viewportMenuPopover = $derived<PopoverOptions | null>(
    contextMenu
      ? {
          anchor: { kind: "point", x: contextMenu.x, y: contextMenu.y },
          dismiss: {
            pointer: "pointerdown",
            contextmenu: true,
            scroll: true,
            resize: true,
            escape: "capture",
          },
          menuKeyboard: true,
          onDismiss: () => {
            contextMenu = null;
            contextHtmlTarget = null;
            contextSvgTarget = null;
            if (active) term?.focus();
          },
        }
      : null,
  );

  function closeContextMenu(then?: () => void, options: { focusTerminal?: boolean } = {}) {
    contextMenu = null;
    contextHtmlTarget = null;
    contextSvgTarget = null;
    then?.();
    if (options.focusTerminal !== false && active) term?.focus();
  }

  async function pasteFromContextMenu() {
    contextMenu = null;
    contextHtmlTarget = null;
    contextSvgTarget = null;
    const read = await readClipboardText();
    if (!read.ok) {
      warning =
        read.reason === "unavailable"
          ? "Clipboard paste is unavailable in this environment."
          : "Couldn't read clipboard for paste.";
      return;
    }
    if (!read.text) return;
    // Clipboard text is not the app's own insert: it takes the pasted path, which
    // asks before control characters or unbracketed lines reach the session.
    const current = term;
    if (disposed || exited) warning = "That session has ended.";
    else if (!current || !guardedPaste) warning = "That session is not ready for input yet.";
    else {
      guardedPaste(read.text, current);
      current.focus();
    }
  }

  /** The DOM paste path's `pastePlainText`, set on mount, for a paste that starts outside a paste event. */
  let guardedPaste: ((raw: string, current: NonNullable<typeof term>) => void) | null = null;

  export async function exportOutput() {
    try { await saveExport({ kind: "terminal_output", fileName: "terminal-output.txt", data: await readRetainedOutput() }); }
    catch (err) { if (!disposed) warning = describeError(err, "terminal"); }
  }

  /**
   * The panel is about to move this pane's box along with many others (unzoom): hold
   * the fits that follow and fit once after the layout is quiet.
   */
  export function holdFits(cause: ResizeCause) {
    fits.hold(cause, FIT_UNZOOM_SETTLE_MS);
  }

  /** Suppresses intermediate SIGWINCH storms while a dock or split sash is actively dragged. */
  export function setDragging(dragging: boolean) {
    fits.setDragging(dragging);
  }

  /** Injects text (file `@path` reference, selection range, or dropped paths) into the live PTY. */
  export function insertText(text: string, options?: { focus?: boolean }): boolean {
    return insertChecked(text, options) === null;
  }

  /** That terminal was this session's until another engine took over: the session is the same. */
  const changedEngine = (was: SessionTerminal | null) => was instanceof RustTerminal && !(term instanceof RustTerminal) && rustRefused;

  const PASTE_MODE_CHANGED = "The program changed how it takes pasted text at that moment, so nothing was inserted. Paste it again.";

  /** Pieces of output that xterm has not read yet. The modes it answers with are from before them. */
  let unreadOutput = 0;
  const pasteWait = createPasteWait(() => unreadOutput, () => { syncFrames.flush(); rafWrites.flushSync(); }, (error) => {
    diagnostics.error("terminal:input", `Input held behind a paste was not sent: ${describeError(error, "terminal")}`);
  });

  /**
   * Pastes text planned for a program that takes pastes in brackets, or not. Output that xterm has
   * not read yet may change that, so it is read first; the Rust engine asks itself at the paste's turn.
   * `refused` plans it anew, ahead of what was typed behind it.
   */
  function pasteInto(current: SessionTerminal, text: string, bracketed: boolean, refused?: () => void): Promise<PasteEnd> {
    const answered = (end: PasteEnd): PasteEnd => {
      if (end === "refused") refused?.();
      return end;
    };
    if (current instanceof RustTerminal) return current.paste(text, bracketed).then(answered);
    return Promise.resolve(pasteWait.inTurn(current, (): PasteEnd => {
      if (disposed) return "lost";
      if (current.modes.bracketedPasteMode !== bracketed) return answered("refused");
      current.paste(text);
      return "taken";
    })).catch((): PasteEnd => "lost");
  }

  /**
   * `insertText` that says why it did nothing: null when the text went in, the
   * reason otherwise. A block with line breaks goes in only as one bracketed
   * paste (`planInsert`); typed, its first break would submit it.
   */
  export function insertChecked(text: string, options?: { focus?: boolean; pageText?: boolean; pasted?: (end: Promise<PasteEnd>) => void }): string | null {
    if (!text) return "There is nothing to insert.";
    // Text a web page wrote: decided by what this tab was started as.
    if (options?.pageText && !takesPageText(launcher)) return PAGE_TEXT_REFUSAL;
    if (disposed || exited) return "That session has ended.";
    const current = term ?? leaving;
    if (current) {
      const plan = planInsert(text, { bracketed: current.modes.bracketedPasteMode, shell: launcher === "shell" });
      if (plan.kind === "refuse") return plan.reason;
      if (plan.kind === "paste") {
        const owner = lifecycle;
        const bracketed = current.modes.bracketedPasteMode;
        // Planned for the other mode: what is right for this one is decided anew.
        const anew = () => {
          if (disposed || lifecycle !== owner) return;
          const refusal = current.modes.bracketedPasteMode === bracketed ? PASTE_MODE_CHANGED : insertChecked(text, options);
          if (refusal) warning = refusal;
        };
        const pasted = pasteInto(current, plan.text, bracketed, options?.pasted ? undefined : anew);
        options?.pasted?.(pasted);
      } else current.input(plan.text, true);
      if (options?.focus !== false) current.focus();
      return null;
    }
    if (lifecycle) {
      if (/[\r\n]/.test(text)) return "That session has no terminal to paste a block of lines into yet.";
      return typeRaw(text) ? null : "That session took no input.";
    }
    return "That session is not ready for input yet.";
  }

  /**
   * The prompt box's Send: the text goes in as the person's own input
   * (`insertChecked`), then Return after the paste settles
   * (`terminal/agentComposer.ts`).
   */
  export function submitPrompt(text: string): Promise<ComposerOutcome> {
    // Return belongs to the session that took the text: a restart during the
    // settle replaces `term` and `lifecycle`, and the new session never saw it.
    let target: { term: SessionTerminal | null; lifecycle: typeof lifecycle } = { term: null, lifecycle: null };
    let pasted: Promise<PasteEnd> = Promise.resolve("taken");
    return submitComposedPrompt(text, {
      hold: () => composerHoldReason,
      insert: (body) => {
        target = { term: term ?? leaving, lifecycle };
        return insertChecked(body, { focus: false, pasted: (end) => { pasted = end; } });
      },
      inserted: async () => {
        const end = await pasted;
        return end === "refused" ? PASTE_MODE_CHANGED : end === "lost" ? "The terminal engine stopped, so the prompt may not have reached the session." : null;
      },
      submit: () => {
        if (disposed || exited) return "That session has ended.";
        const to = term ?? leaving;
        if (lifecycle !== target.lifecycle || (to !== target.term && !changedEngine(target.term))) return "The session restarted before the prompt was submitted.";
        if (to) {
          to.input("\r", true);
          return null;
        }
        if (lifecycle) {
          typeRaw("\r");
          return null;
        }
        return "That session is not ready for input yet.";
      },
      wait: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
    });
  }

  /** Paths as this session's program reads them from the folder it is in. "" when none can be written safely. */
  export function formatPaths(paths: readonly string[]): string {
    const startedAt = startDir ? absoluteIn(workPath, startDir) : workPath;
    return formatDroppedPathsForSession(paths, {
      launcher,
      repoPath: workPath,
      // An agent stays where it started. A shell that does not report its folder may have left it.
      cwd: activeOsc7Path ?? (launcher === "shell" ? null : startedAt),
      windows: get(hostPlatform).os === "windows",
      shell: shellPath || null,
    });
  }

  export function isLive(): boolean {
    return !disposed && !exited;
  }

  /** Sends a command line from the accessible input bar to a plain shell's PTY. An agent's text goes through `submitPrompt`. */
  export function submitAccessibleCommand(command: string): boolean {
    if (disposed || exited || !plainShell || commandHoldReason !== null) return false;
    const payload = `${command}\r`;
    const to = term ?? leaving;
    if (to) {
      to.input(payload, true);
      return true;
    }
    if (lifecycle) {
      typeRaw(payload);
      return true;
    }
    return false;
  }

  /**
   * Writes raw bytes directly to this PTY (used by split broadcast input without re-emitting onData).
   * "left-out": a pasted block this pane would run line by line, so none of it was written.
   */
  export function sendRawInput(data: string, binary = false): boolean | "left-out" | Promise<boolean | "left-out"> {
    if (disposed || exited || !lifecycle) return false;
    const current = term ?? leaving;
    // A pasted block is judged by the mode this pane is in after the output it has not read.
    const unread = !binary && data.includes(PASTE_START) && !(current instanceof RustTerminal) ? current : null;
    // Behind this pane's own paste, if one waits: broadcast input must not overtake it.
    const sent = pasteWait.inTurn(unread, (): boolean | "left-out" => {
      if (disposed || exited || !lifecycle) return false;
      if (!binary && broadcastLeavesOut(data, (term ?? leaving)?.modes.bracketedPasteMode ?? false)) return "left-out";
      typeRaw(binary ? data : adaptBroadcastInput(data, (term ?? leaving)?.modes.bracketedPasteMode ?? false), binary);
      return true;
    });
    // Already reported: the pane that sent it is told it was not written.
    return sent instanceof Promise ? sent.catch(() => false) : sent;
  }

  /** What this terminal's fit measured, for the grid a pane beside it would hold; null out of sight. */
  export function fitMetrics(): FitMetrics | null {
    if (disposed || !term || !hasRenderedBox(container)) return null;
    return readFitMetrics(term);
  }

  export function backendSessionId(): string | null {
    return nativeSessionId || null;
  }

  let repinning = false;
  /**
   * Puts the view back at the tail, once per frame until it takes or the pin's
   * window ends. The first frames after a show can still hold the viewport's
   * stale position, which makes a single `scrollToBottom` a no-op; and not from
   * inside the scroll event that asked, which the viewport is still handling.
   */
  function repinToTail(t: XTerm) {
    if (repinning) return;
    repinning = true;
    const step = () => {
      if (disposed || !revealPin.shouldRepin(isScrolledBack(t.buffer.active))) { repinning = false; return; }
      const glide = t.options.smoothScrollDuration;
      if (glide) t.options.smoothScrollDuration = 0;
      // A real scroll first: xterm sizes its scroll area on scroll events, and the size it holds may stop short of the tail.
      try { t.scrollLines(-1); t.scrollToBottom(); } finally { if (glide) t.options.smoothScrollDuration = glide; }
      requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }

  /** Called by the panel when this tab becomes visible again. */
  /** `reveal` is deciding the renderer and fits right after; a swap inside it must not fit first. */
  let revealingGpu = false;

  export function reveal(cause: ResizeCause = "reveal") {
    // Decide the renderer first, then measure: a pane shown after its GPU hold
    // ran out would otherwise be fitted at DOM metrics and again, a frame later,
    // at WebGL's, which is two PTY resizes and two repaints of a full-screen
    // program for one show.
    if (gpu && opened && hasRenderedBox(container)) {
      const enabled = get(interfaceStore).terminalGpu;
      revealingGpu = true;
      try { gpu.sync(enabled, enabled); } finally { revealingGpu = false; }
    }
    // Measure immediately if the pane already has a layout box so the first
    // visible frame paints the real grid rather than a 1-frame stale size;
    // `fits.settle()` then confirms on the next animation frame.
    // `cause` names why the pane is being refitted: a pane that was just shown is a
    // reveal, but a zoom or a panel toggle beside a pane that stayed on screen is not.
    fitNow(cause);
    // After the layout that shows this pane (next frame, before it paints),
    // once: the box has its real size by then, and the observer's own fit for
    // the same change finds the grid already right.
    fits.settle(undefined, cause);
    // The grid has no PTY behind it while the bypass prompt waits, so every
    // way back to this tab (Escape out of a menu, "View agent session", a
    // notification) lands on the prompt's safer answer instead.
    if (awaitingAcknowledgement) declineButton?.focus({ preventScroll: true });
    // Focus the reader put on one of this pane's controls, or on a text field in it, stays there.
    // Asked untracked: an effect calls this, and following the panel's tab here would take focus again on every new title.
    else if (untrack(() => arrivedByFocus?.()) || isTypingBesideTerminal(document.activeElement, container?.closest("[data-pane-id]"))) return;
    else if (findOpen) findInput?.focus();
    else term?.focus();
  }

  export async function openFind() {
    const selected = term?.getSelection();
    if (selected && !selected.includes("\n")) query = selected.slice(0, SEARCH_QUERY_LIMIT);
    findOpen = true;
    await tick();
    if (!disposed && active) {
      findInput?.focus();
      findInput?.select();
    }
  }

  function closeFind() {
    findOpen = false;
    clearFind();
    if (active) term?.focus();
  }

  function clearFind() {
    searchAddon?.clearDecorations();
    if (term instanceof RustTerminal) void term.find("", { caseSensitive, backwards: false, incremental: false });
  }

  /** The Rust engine finds, highlights and scrolls to the match; the counts come back. */
  async function findInRust(t: RustTerminal, backwards: boolean, incremental: boolean) {
    suppressSelectToCopy = true;
    try {
      const found = await t.find(query, { caseSensitive, backwards, incremental });
      if (!found || term !== t) return;
      resultCount = found.count;
      resultIndex = found.index;
      if (found.range) {
        clearMatchFromFindBar();
        revealPin.gesture();
      }
    } finally {
      suppressSelectToCopy = false;
    }
  }

  /** The find bar's height plus its gap from the top edge, in CSS px. */
  const FIND_BAR_COVER_PX = 44;

  function runFind(backwards = false, incremental = false) {
    if (term instanceof RustTerminal) { void findInRust(term, backwards, incremental); return; }
    if (!searchAddon) return;
    const nextKey = JSON.stringify([query, caseSensitive]);
    // addon-search 0.16 assigns its options before comparing them, so a case
    // toggle alone leaves old highlights/counts cached. Invalidate at this seam.
    if (searchKey !== nextKey) searchAddon.clearDecorations();
    searchKey = nextKey;
    if (!query) {
      searchAddon.clearDecorations();
      resultCount = 0;
      resultIndex = -1;
      return;
    }
    // A find that moves the view does so on purpose, from the find bar or the re-run when the tab comes back, both
    // outside the container the reader's gestures are heard on: it is the app's scroll, not the viewport settling.
    // A find that moves nothing (no match, or a match already on screen) is neither, so the pin stays: it is stood
    // down for the find, which would otherwise be repinned away from its match, and restored if the view did not move.
    const resumePin = revealPin.suspend();
    const viewportBefore = term?.buffer.active.viewportY;
    const options = {
      caseSensitive, incremental,
      decorations: buildSearchDecorations(tokenReader()),
    };
    let found = false;
    suppressSelectToCopy = true;
    try {
      found = backwards ? searchAddon.findPrevious(query, options) : searchAddon.findNext(query, options);
    } finally {
      suppressSelectToCopy = false;
    }
    const cleared = clearMatchFromFindBar();
    // The view's own scroll can be a smooth one still under way, so its position is not read as the answer: a
    // match outside the rows shown before the find is a scroll that is coming.
    const matchRow = found ? term?.getSelectionPosition()?.start.y : undefined;
    const rowsShown = term?.rows ?? 0;
    const offscreen = matchRow !== undefined && viewportBefore !== undefined
      && (matchRow < viewportBefore || matchRow >= viewportBefore + rowsShown);
    if (cleared || offscreen || term?.buffer.active.viewportY !== viewportBefore) revealPin.gesture();
    else resumePin();
  }

  /** The find bar floats over the top rows; scroll a match out from under it. */
  function clearMatchFromFindBar(): boolean {
    const t = term;
    if (!t || !findOpen || t.rows <= 0) return false;
    const start = t.getSelectionPosition()?.start;
    if (!start) return false;
    const rows = overlayRowsFor(FIND_BAR_COVER_PX, (container?.clientHeight ?? 0) / t.rows);
    const lines = linesToClearOverlay(start.y - t.buffer.active.viewportY, rows, t.buffer.active.viewportY);
    if (lines > 0) t.scrollLines(-lines);
    return lines > 0;
  }

  function handleFindKey(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeFind();
    } else if (event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      runFind(event.shiftKey);
    }
  }

  /**
   * What this session is running and where. Bounded (CONTEXT_READ_MS, whose
   * reason is in `inputQueue.ts`): a stuck query must not hold up the close or
   * the new tab that asked. The answer keeps "could not tell" apart from
   * "nothing is running" (see `ContextRead`); the decision logic is in
   * `readSessionContext`, which this only feeds the tab's own state.
   */
  export async function readContext(): Promise<ContextRead> {
    const sessionId = nativeSessionId;
    const program = shellPath;
    const read = await readSessionContext(
      { sessionId, current: Boolean(sessionId && lifecycle?.isCurrent(sessionId)), spawning, exited, holding: lifecycle?.holding() ?? false },
      (id) => terminalDeadline(invoke<unknown>("cmd_terminal_context", { sessionId: id }), CONTEXT_READ_MS, "Reading terminal context"),
    );
    // Taken over from Sessions, a saved launcher's tab says only `shell`: its program is the work.
    return launcher === "shell" && attachSessionId && !isShellProgram(program) ? busyWithOwnProgram(read, program) : read;
  }

  function setFontSize(size: number) {
    fontSize = clampTerminalFontSize(size);
    interfaceStore.setTerminalFontSize(fontSize);
    if (term) term.options.fontSize = fontSize;
    // Font metrics settle at layout; ResizeObserver also handles the changed box.
    refitAfterMetricsChange();
  }

  export function handleViewChord(event: KeyboardEvent): boolean {
    if (!active || event.defaultPrevented) return false;
    const jump = commandJumpChord(
      event,
      $hostPlatform.os,
      term?.buffer.active.type === "alternate",
    );
    if (jump && term) {
      const targetLine = commandBlocks.jumpTarget(term.buffer.active.viewportY, jump);
      if (targetLine !== null) {
        event.preventDefault();
        event.stopPropagation();
        revealPin.gesture();
        term.scrollToLine(targetLine);
        return true;
      }
    }
    const chord = terminalViewChord(event, $hostPlatform.os);
    if (!chord) return false;
    if (chord === "copy-selection") {
      if (!term?.hasSelection() && $hostPlatform.os === "macos") return false;
      event.preventDefault();
      event.stopPropagation();
      void copySelection();
      return true;
    }
    event.preventDefault();
    event.stopPropagation();
    if (chord === "copy-last-output") void copyLastCommandOutput();
    else if (chord === "find") void openFind();
    else if (chord === "zoom-reset") setFontSize(TERMINAL_FONT_DEFAULT);
    else setFontSize(fontSize + (chord === "zoom-in" ? 1 : -1));
    return true;
  }

  export function clearScrollback() {
    // A host read still out for an ended tab would put back, when it lands,
    // the history this clears.
    endedHydrator.invalidate();
    exitCopyMode();
    clearFind();
    commandDecorations.clear();
    commandBlocks.clear();
    hasCompletedBlock = false;
    term?.clear();
    if (findOpen) runFind(false, true);
    else if (active) term?.focus();
  }

  function scrollToLatest() {
    term?.scrollToBottom();
    term?.focus();
  }

  /** What the reader does to move or use the view: after one of these a scroll is theirs (`revealPin.ts`). */
  const READER_GESTURES = ["wheel", "pointerdown", "touchstart", "keydown"] as const;

  const ERASE_CAPTURE_EVENTS = ["keydown", "keyup", "keypress", "beforeinput", "input", "compositionstart", "compositionupdate", "compositionend"] as const;

  function eraseInputFromDom(event: Event): TerminalInputEvent {
    const source = event as KeyboardEvent & InputEvent;
    return {
      type: event.type,
      key: typeof source.key === "string" ? source.key : undefined,
      keyCode: typeof source.keyCode === "number" ? source.keyCode : undefined,
      ctrlKey: source.ctrlKey === true,
      altKey: source.altKey === true,
      metaKey: source.metaKey === true,
      shiftKey: source.shiftKey === true,
      repeat: source.repeat === true,
      isComposing: source.isComposing === true,
      inputType: typeof source.inputType === "string" ? source.inputType : undefined,
      data: typeof source.data === "string" ? source.data : null,
      applicationCursor: term?.modes?.applicationCursorKeysMode === true,
      code: typeof source.code === "string" ? source.code : undefined,
      screenReader: term?.options.screenReaderMode === true,
      timeStamp: Number.isFinite(event.timeStamp) ? event.timeStamp : undefined,
    };
  }

  const hardenedHelpers = new WeakSet<HTMLTextAreaElement>();
  function hardenHelper(textarea: HTMLTextAreaElement) {
    if (hardenedHelpers.has(textarea)) return;
    applyHelperTextareaHardening(textarea);
    hardenedHelpers.add(textarea);
  }

  onMount(() => {
    const host = container;
    const eraseGuard = createEraseGuard();
    /** Pending arm expiries, cleared with the view so none outlives it. */
    const armTimers = new Set<ReturnType<typeof setTimeout>>();
    const expireLater = (gen: number, ms: number) => {
      const timer = setTimeout(() => { armTimers.delete(timer); eraseGuard.expire(gen); }, ms);
      armTimers.add(timer);
    };
    // After xterm's own keydown (a capture listener on the same textarea,
    // registered later, runs after it): what xterm actually did, not a guess.
    const onXtermKeydown = (event: Event) => eraseGuard.observe(event.defaultPrevented);
    // No keyup arrives for a key held while focus leaves.
    const onHelperBlur = () => eraseGuard.reset();
    let observedHelper: HTMLTextAreaElement | null = null;
    /**
     * The canvas reports a lost context the moment it happens. The addon's own
     * `onContextLoss` waits three seconds for a restore first, with a blank
     * canvas on screen meanwhile; this falls back to the DOM renderer at once.
     * Captured on the host because the event does not bubble.
     */
    const onContextLost = (event: Event) => gpu?.lose(event.target);
    const onCopyCapture = (event: ClipboardEvent) => {
      if (!term) return;
      if (!term.hasSelection()) {
        // Prevent xterm's internal copy handler from writing "" to the clipboard when nothing is selected.
        event.stopPropagation();
        return;
      }
      const normalized = normalizeSelectedText(term.getSelection());
      if (!normalized) {
        event.stopPropagation();
        return;
      }
      if (event.clipboardData) {
        event.clipboardData.setData("text/plain", normalized);
        event.preventDefault();
        event.stopPropagation();
        warning = null;
        copiedLabel = "Copied";
        copyFlash.flash();
      }
    };
    const onHostPointerDown = (event: PointerEvent) => {
      if (event.button === 0) selectToCopy.onPointerDown(event.button);
    };
    const onReaderGesture = () => revealPin.gesture();
    const onWindowPointerUp = () => {
      selectToCopy.onPointerUp();
    };
    const onViewportContextMenu = (event: MouseEvent) => {
      const mouseTrackingMode = (
        term as unknown as { modes?: { mouseTrackingMode?: string } } | null
      )?.modes?.mouseTrackingMode;
      if (mouseTrackingMode && mouseTrackingMode !== "none" && !event.shiftKey && !event.altKey) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      const asked = ++contextMenuAsked;
      const pointerCell = pointerTerminalCell(event);
      const current = term;
      // The link shown under the pointer now, whatever is there once the rows have come.
      const hoveredAtPointer =
        pointerCell && isCellInTerminalRange(hoveredLinkRange, pointerCell.row1, pointerCell.col1)
          ? hoveredLinkRaw
          : null;
      if (!(current instanceof RustTerminal) || !pointerCell) {
        openViewportContextMenu(event, hoveredAtPointer, tokenUnderTerminalPointer(pointerCell));
        return;
      }
      // Its text is in the engine: here are only the rows of the last hover, and none once a line was printed since.
      void current.loadAround(pointerCell.row1 - 1, CONTEXT_ROWS_WITHIN_MS).catch(() => null).then((line) => {
        // Tasks, Agents and Fleet hide the page around this terminal, which stays `onscreen` for them.
        if (disposed || !onscreen || !hasRenderedBox(container) || asked !== contextMenuAsked) return;
        // Without the row that was clicked the menu names no file: another one would be the wrong one.
        const token = line === null || term !== current ? null : tokenUnderTerminalPointer({ row1: line + 1, col1: pointerCell.col1 });
        openViewportContextMenu(event, hoveredAtPointer, token);
      });
    };
    const overtakeContextMenu = (event: Event) => {
      // Held down while clicking, Ctrl or Shift repeats its keydown on Windows and Linux.
      if (event instanceof KeyboardEvent && ["Control", "Shift", "Alt", "Meta"].includes(event.key)) return;
      contextMenuAsked += 1;
    };
    const openViewportContextMenu = (event: MouseEvent, hoveredAtPointer: string | null, pointerToken: string | null) => {
      hasActiveSelection = Boolean(term?.hasSelection());
      hasCompletedBlock = commandBlocks.lastCompletedBlock() !== null;
      const selected = term?.hasSelection() ? term.getSelection() : null;
      // Resolve by pointer proximity first (hovered link -> cell token -> selection)
      // so right-clicking an SVG token never loses to an unrelated HTML selection.
      const hoveredHtml = resolveTerminalHtmlCandidate(hoveredAtPointer, workPath, activeCwdSubdir);
      const hoveredSvg = hoveredHtml
        ? null
        : resolveTerminalSvgCandidate(hoveredAtPointer, workPath, activeCwdSubdir);
      const tokenHtml =
        hoveredHtml || hoveredSvg
          ? null
          : resolveTerminalHtmlCandidate(pointerToken, workPath, activeCwdSubdir);
      const tokenSvg =
        hoveredHtml || hoveredSvg || tokenHtml
          ? null
          : resolveTerminalSvgCandidate(pointerToken, workPath, activeCwdSubdir);
      const selectedHtml =
        hoveredHtml || hoveredSvg || tokenHtml || tokenSvg
          ? null
          : resolveTerminalHtmlCandidate(selected, workPath, activeCwdSubdir);
      const selectedSvg =
        hoveredHtml || hoveredSvg || tokenHtml || tokenSvg || selectedHtml
          ? null
          : resolveTerminalSvgCandidate(selected, workPath, activeCwdSubdir);
      contextHtmlTarget = hoveredHtml ?? tokenHtml ?? selectedHtml;
      contextSvgTarget = hoveredSvg ?? tokenSvg ?? selectedSvg;
      contextMenu = { x: event.clientX, y: event.clientY };
    };
    const pastePlainText = (raw: string, current: SessionTerminal, tries = 0) => {
      const bracketed = current.modes.bracketedPasteMode;
      const plan = planPaste(raw, bracketed, broadcasting);
      const owner = lifecycle;
      const paste = () => {
        const to = term ?? leaving;
        if (disposed || lifecycle !== owner || !to || (to !== current && !changedEngine(current))) return;
        // The answer was about the other mode, or nobody was asked: plan it again for this one.
        const again = () => { if (tries < 2) pastePlainText(raw, to, tries + 1); else warning = PASTE_MODE_CHANGED; };
        if (to.modes.bracketedPasteMode !== bracketed) { again(); return; }
        void pasteInto(to, plan.text, bracketed, () => { if (!disposed && lifecycle === owner) again(); });
      };
      if (!plan.question) { paste(); return; }
      void askConfirm({ ...plan.question, confirmLabel: "Paste" }).then((confirmed) => {
        if (confirmed) paste();
        if (!disposed && lifecycle === owner) (term ?? leaving)?.focus();
      });
    };
    const pasteImageFile = (imageFile: File, current: SessionTerminal) => {
      void clipboardImageToPngBase64(imageFile)
        .then((pngBase64) =>
          invoke<string>("cmd_terminal_save_clipboard_image", {
            tabId,
            pngBase64,
          }),
        )
        .then((savedPath) => {
          if (disposed || ((term ?? leaving) !== current && !changedEngine(current))) return;
          const formatted = formatPaths([savedPath]);
          insertText(formatted, { focus: true });
        })
        .catch((err) => {
          if (!disposed) warning = `Couldn't paste the clipboard image: ${describeError(err, "terminal")}`;
        });
    };
    /**
     * Every paste goes through `planPaste`: bracketed-paste markers inside the
     * clipboard are removed, and a paste that would run before it is read asks
     * first. Ahead of xterm's own listeners, which never strip the markers.
     */
    const onPasteCapture = (event: Event) => {
      if (!(event instanceof ClipboardEvent) || !host || !(event.target instanceof Node) || !host.contains(event.target)) return;
      const current = term ?? leaving;
      if (!current) return;
      const imageFile = extractClipboardImageFile(event.clipboardData);
      const raw = event.clipboardData?.getData("text/plain");
      const mayHoldFiles = clipboardMayHoldFiles(event.clipboardData, raw ?? "");
      if (mayHoldFiles) {
        event.preventDefault();
        event.stopPropagation();
        void invoke<string[]>("cmd_terminal_clipboard_files")
          .catch(() => [] as string[])
          .then((paths) => {
            if (disposed || ((term ?? leaving) !== current && !changedEngine(current))) return;
            if (paths.length > 0) {
              const formatted = formatPaths(paths);
              insertText(formatted, { focus: true });
              return;
            }
            if (imageFile) {
              pasteImageFile(imageFile, current);
              return;
            }
            if (raw) {
              pastePlainText(raw, current);
            }
          });
        return;
      }
      if (imageFile) {
        event.preventDefault();
        event.stopPropagation();
        pasteImageFile(imageFile, current);
        return;
      }
      if (raw === undefined) return;
      event.preventDefault();
      event.stopPropagation();
      pastePlainText(raw, current);
    };
    const onEraseCapture = (event: Event) => {
      const target = event.target;
      if (!(target instanceof HTMLTextAreaElement) || !target.classList.contains("xterm-helper-textarea")) return;
      if (host && !host.contains(target)) return;
      hardenHelper(target);
      // Before the editing maps and the erase guard below, which send bytes themselves.
      if (copyMode.active) {
        captureCopyModeInput(event);
        return;
      }
      if (event instanceof KeyboardEvent) {
        const asChord = webkit229ChordEvent(event);
        if (asChord && (handleViewChord(asChord) || onChord(asChord))) {
          target.value = "";
          event.preventDefault();
          event.stopPropagation();
          return;
        }
        // Before the erase guard: ⌘⌫ is a Backspace keydown, and the guard
        // would send it as a single DEL. Shift+Enter sends ESC CR for
        // multi-line prompts in coding agent TUIs and normal-screen shells.
        const alternateScreen = term?.buffer.active.type === "alternate";
        const edit = event.type === "keydown"
          ? (macLineEditing(event, $hostPlatform.os, alternateScreen) ??
             agentPromptKeymap(event, launcher, alternateScreen))
          : null;
        if (edit !== null) {
          target.value = "";
          event.preventDefault();
          event.stopPropagation();
          eraseGuard.reset();
          const to = term ?? leaving;
          if (to) to.input(edit, true);
          else typeRaw(edit);
          return;
        }
      }
      const decision = eraseGuard.decide(eraseInputFromDom(event));
      if (decision.clearTextarea && !(event as KeyboardEvent).isComposing) target.value = "";
      const swallowed = /len=(\d+)/.exec(decision.detail);
      const dump = swallowed !== null && Number(swallowed[1]) > 1;
      if (decision.trace === "suppress" && dump) console.info("[gitpulse-terminal]", decision.detail);
      else if (decision.trace) console.debug("[gitpulse-terminal]", decision.detail);
      if (decision.releaseAfterTail) {
        const gen = decision.generation;
        queueMicrotask(() => expireLater(gen, 0));
      }
      if (decision.armTtlMs !== null) expireLater(decision.generation, decision.armTtlMs);
      // Through xterm, as if typed: it scrolls to the prompt, honours
      // disableStdin, and fires onData, which is the one path to the PTY.
      if (decision.send) {
        const to = term ?? leaving;
        if (to) to.input(decision.send, true);
        else typeRaw(decision.send);
      }
      if (decision.cancelDefault) event.preventDefault();
      if (decision.suppress) event.stopPropagation();
    };
    if (host) {
      // Parent capture is registered before open(), so it runs before xterm
      // binds the helper textarea. One Backspace is one erase; the WebKit
      // keypress / insertText that would type the deleted line back never
      // reaches xterm, including the keyCode 229 path that resends the textarea.
      for (const type of ERASE_CAPTURE_EVENTS) host.addEventListener(type, onEraseCapture, true);
      host.addEventListener("paste", onPasteCapture, true);
      guardedPaste = pastePlainText;
      host.addEventListener("webglcontextlost", onContextLost, true);
      host.addEventListener("copy", onCopyCapture, true);
      host.addEventListener("pointerdown", onHostPointerDown, true);
      for (const type of READER_GESTURES) host.addEventListener(type, onReaderGesture, { capture: true, passive: true });
      for (const type of ["pointerdown", "keydown"] as const) window.addEventListener(type, overtakeContextMenu, true);
      window.addEventListener("pointerup", onWindowPointerUp);
      window.addEventListener("pointercancel", onWindowPointerUp);
      // The native window's live-resize is a drag of its own: the PTY hears the
      // final size once, after the gesture settles, not at the fit throttle's rate.
      window.addEventListener("resize", onWindowResize);
      host.addEventListener("contextmenu", onViewportContextMenu);
      mountTerm = (t) => {
        t.open(host);
        const engine = t instanceof RustTerminal ? "rust" : "xterm";
        host.setAttribute("data-engine", engine);
        uncountTerminal?.();
        uncountTerminal = countTerminal(engine);
        host.setAttribute("data-grid", `${t.cols}x${t.rows}`);
        if (t instanceof RustTerminal) t.setShown(onscreen);
        else mountXterm(t);
        hardenHelper(t.textarea!);
        observedHelper?.removeEventListener("keydown", onXtermKeydown, true);
        observedHelper?.removeEventListener("blur", onHelperBlur);
        observedHelper = t.textarea!;
        observedHelper.addEventListener("keydown", onXtermKeydown, true);
        observedHelper.addEventListener("blur", onHelperBlur);
      };
      const mountXterm = (t: XTerm) => {
        openXterm = t;
        ligaturesAddon = null;
        void applyLigatures();
        // One cell width under both renderers: a swap never changes the grid (see cellAdvance.ts).
        host.setAttribute("data-cell-pin", pinCellAdvance(t) ? "on" : "off");
        scrollFeel = createScrollFeel(t, { enabled: () => get(interfaceStore).terminalSmoothWheel, onSample: wheelDiagnostic() });
        gpu = createGpuRenderer({
          attach: () => attachWebglAddon(t, () => new WebglAddon()),
          refresh: () => t.refresh(0, t.rows - 1),
          onChange: (state, previous, transient) => {
            renderer = state;
            // The metrics of the renderer that just took over are valid in this
            // same task (E4: proposeDimensions answers at once), so the grid is
            // fitted to the renderer it will keep, or held through a transient one.
            // `reveal` fits itself, after this decision, so it sends one resize.
            if (!revealingGpu && fitActionForRendererChange(state, previous, transient, onscreen) === "refit") fitNow("swap");
            else cellSizeWatch();
            terminalResizeLog.renderer({ sessionId: nativeSessionId || tabId, from: previous, to: state, reason: state === "reset" ? "context-loss" : "sync" });
          },
          onContextLoss: () => terminalResizeLog.contextLoss({ sessionId: nativeSessionId || tabId, renderer }),
        });
        opened = true;
      };
      const t = ensureTerm();
      if (t) mountTerm(t);
      stopResize = observeResize(host, () => {
        if (!disposed) fits.observed();
      });
      refitIfResized("spawn");
    }
    // themeStore publishes before a View Transition applies its CSS. Observe
    // the actual class/style commit too, including accent and glass changes.
    themeObserver = new MutationObserver(applyTheme);
    themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "style"] });
    lifecycle = createLifecycle();
    let unlistenPeerInbox: (() => void) | null = null;
    if (isTauri()) {
      void listen("gitpulse-peer-inbox", (event) => {
        if (disposed || !launcher) return;
        const wake = parsePeerWake(event.payload);
        if (!wake) return;
        const currentProvider =
          (nativeSessionId ? get(sessionActivity).get(nativeSessionId)?.providerSessionId : null) ??
          hostedId;
        if (
          !peerWakeMatchesTab(wake, {
            sessionId: nativeSessionId || null,
            providerSessionId: currentProvider ?? null,
          })
        ) {
          return;
        }
        showPeerWake(wake);
      })
        .then((stop) => {
          if (disposed) stop();
          else unlistenPeerInbox = stop;
        })
        .catch(() => {});
    }
    // Awaited before the spawn so the launch reflects the saved default mode
    // rather than the one the store starts at.
    // A plain shell takes no mode but waits too: the same read sets the session
    // limit, and a slot reserved before it is judged by the built-in one.
    startWatch.waiting();
    void Promise.allSettled([loadAgentDefaults()])
      .then(() => {
        // Read after the load settles, from the store rather than the
        // resolved value, so a failed read falls back to "the CLI's own
        // default" rather than to a stale mode.
        permissionMode = resolvePermissionMode();
      })
      .finally(() => {
        if (disposed) return;
        // A launch that turns permission checks off waits to be agreed to.
        // Nothing spawns until it is; the reader sees why, not a blank tab.
        if (requiresAcknowledgement(permissionMode) && !acknowledgedBypass) {
          startWatch.stop();
          awaitingAcknowledgement = true;
          return;
        }
        void spawnPty();
      });
    window.addEventListener("pagehide", flushBackendTitleSync);
    return () => {
      window.removeEventListener("pagehide", flushBackendTitleSync);
      flushBackendTitleSync();
      if (host) {
        for (const type of ERASE_CAPTURE_EVENTS) host.removeEventListener(type, onEraseCapture, true);
        host.removeEventListener("paste", onPasteCapture, true);
        host.removeEventListener("webglcontextlost", onContextLost, true);
        host.removeEventListener("copy", onCopyCapture, true);
        host.removeEventListener("pointerdown", onHostPointerDown, true);
        for (const type of READER_GESTURES) host.removeEventListener(type, onReaderGesture, { capture: true });
        for (const type of ["pointerdown", "keydown"] as const) window.removeEventListener(type, overtakeContextMenu, true);
        window.removeEventListener("pointerup", onWindowPointerUp);
        window.removeEventListener("pointercancel", onWindowPointerUp);
        window.removeEventListener("resize", onWindowResize);
        host.removeEventListener("contextmenu", onViewportContextMenu);
      }
      observedHelper?.removeEventListener("keydown", onXtermKeydown, true);
      observedHelper?.removeEventListener("blur", onHelperBlur);
      observedHelper = null;
      for (const timer of armTimers) clearTimeout(timer);
      armTimers.clear();
      unlistenPeerInbox?.();
      unlistenPeerInbox = null;
      if (peerWakeTimer) { clearTimeout(peerWakeTimer); peerWakeTimer = null; }
      if (peerFallbackTimer) { clearTimeout(peerFallbackTimer); peerFallbackTimer = null; }
      disposed = true;
      startWatch.stop();
      endedHydrator.invalidate();
      firstCommand.cancel();
      mountTerm = null;
      selectToCopy.reset();
      copyFlash.dispose();
      titleCoalescer.dispose();
      // Closing the tab is the reader's own end of it, not an incident. A
      // process still running is kept (`lifecycle.dispose`), and so is its
      // conversation's record: the tab that shows it next finds it there.
      withdrawOffer();
      if (hostedId && !hostedLive) hostedClaude.forget(hostedId);
      uncountTerminal?.();
      syncFrames.discard();
      rafWrites.discard();
      for (const owed of credit.releaseAll()) acknowledgeOutput(owed.sessionId, owed.bytes);
      // Before `lifecycle` goes: nothing owed waits for a frame this view
      // will not see. A process kept running is still repaid by a send that
      // has to be made again; nothing is reported once `lifecycle` is gone.
      acks.flush();
      if (nativeSessionId) { terminalAttendance.forget(nativeSessionId); sessionActivity.forget(nativeSessionId); }
      stopAgentMeta?.();
      stopAgentMeta = null;
      lifecycle?.dispose();
      lifecycle = null;
      linkProvider?.dispose();
      linkProvider = null;
      stopResize?.();
      stopResize = null;
      themeObserver?.disconnect();
      themeObserver = null;
      scrollFeel?.detach();
      scrollFeel = null;
      // Before the terminal: the addon gives its slot back to the shared pool.
      gpu?.dispose();
      gpu = null;
      frameProbe.stop();
      commandDecorations.clear();
      commandBlocks.clear();
      graphemeMode?.dispose();
      graphemeMode = null;
      openXterm = null;
      ligaturesAddon?.dispose();
      ligaturesAddon = null;
      term?.dispose();
      term = null;
      searchAddon = null;
      serializeAddon = null;
    };
  });

  /**
   * Toggling screen reader support applies to every live session, not just
   * the next one: someone turning it on has assistive technology running now,
   * and telling them to restart their shells to be read is not an answer.
   */
  //
  // Every live-session setting below is read through a strictly-equal
  // derived. interfaceStore publishes a fresh object per preference write, so
  // a bare `$interfaceStore.x` in these effects re-ran all of them, in every
  // open terminal, on any unrelated write (a pane resize, a surface switch).
  const screenReaderSetting = $derived($screenReaderActive);
  const smoothWheelSetting = $derived($interfaceStore.terminalSmoothWheel);
  const optionAsMetaSetting = $derived($interfaceStore.terminalOptionAsMeta);
  const fontSizeSetting = $derived($interfaceStore.terminalFontSize);
  const gpuSetting = $derived($interfaceStore.terminalGpu);
  const ligaturesSetting = $derived($interfaceStore.terminalLigatures);
  $effect(() => {
    void ligaturesSetting;
    untrack(() => void applyLigatures());
  });
  /**
   * Puts the setting on the xterm on screen. The addon can only join a terminal
   * that is open, and is read when it is first wanted: it brings a font parser,
   * which nobody who leaves this off should load, or depend on to get a terminal.
   */
  async function applyLigatures(): Promise<void> {
    const wanted = () => get(interfaceStore).terminalLigatures;
    if (!wanted()) {
      ligaturesAddon?.dispose();
      ligaturesAddon = null;
      return;
    }
    const target = openXterm;
    if (!target || ligaturesAddon) return;
    try {
      const { LigaturesAddon } = await import("@xterm/addon-ligatures");
      if (disposed || openXterm !== target || ligaturesAddon || !wanted()) return;
      const addon = new LigaturesAddon({ fontFeatureSettings: '"calt" on, "liga" on' });
      target.loadAddon(addon);
      ligaturesAddon = addon;
    } catch (error) {
      diagnostics.warn("terminal:ligatures", `Font ligatures could not be turned on: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  $effect(() => {
    const on = screenReaderSetting;
    // Rust draws on a canvas, which a screen reader cannot read.
    if (term instanceof RustTerminal) { if (on) void fallBackToXterm("the screen-reader tree was turned on", true); }
    else if (term) term.options.screenReaderMode = on;
  });

  /** The wheel glide follows its setting on live sessions too. */
  $effect(() => {
    const smooth = smoothWheelSetting;
    scrollFeel?.refresh();
    if (term instanceof RustTerminal) term.options.smooth = smooth && !prefersReducedMotion();
  });

  /** Option as Meta follows its setting on live sessions too (macOS only). */
  $effect(() => {
    const options = macOptionOptions(get(hostPlatform).os, optionAsMetaSetting);
    if (!term) return;
    term.options.macOptionIsMeta = options.macOptionIsMeta;
    if (!(term instanceof RustTerminal)) term.options.macOptionClickForcesSelection = options.macOptionClickForcesSelection;
  });

  /** Keep the cross-repository session record's title and durable backend ledger aligned with live OSC and custom tab titles. */
  const BACKEND_TITLE_SYNC_DEBOUNCE_MS = 1_500;
  let lastSyncedBackendTitleKey = "";
  let lastSyncedBackendPinned = false;
  let backendTitleSyncTimer: ReturnType<typeof setTimeout> | null = null;
  let pendingBackendTitleSync: {
    sessionId: string;
    title: string | null;
    userNamed: boolean;
    syncKey: string;
  } | null = null;

  function sendBackendTitleSync(item: {
    sessionId: string;
    title: string | null;
    userNamed: boolean;
    syncKey: string;
  }) {
    lastSyncedBackendTitleKey = item.syncKey;
    lastSyncedBackendPinned = item.userNamed;
    void invoke("cmd_terminal_set_title", {
      sessionId: item.sessionId,
      title: item.title,
      userNamed: item.userNamed,
    }).catch(() => {});
  }

  function flushBackendTitleSync() {
    if (backendTitleSyncTimer !== null) {
      clearTimeout(backendTitleSyncTimer);
      backendTitleSyncTimer = null;
    }
    const pending = pendingBackendTitleSync;
    if (!pending) return;
    pendingBackendTitleSync = null;
    sendBackendTitleSync(pending);
  }

  $effect(() => {
    lifecycle?.retitle(title);
    const sessionId = activePtyId;
    const normalizedTitle = title?.trim() || null;
    const pinned = Boolean(userNamed);
    if (pendingBackendTitleSync && pendingBackendTitleSync.sessionId !== sessionId) {
      flushBackendTitleSync();
    }
    if (!sessionId || !isTauri()) return;
    const syncKey = `${sessionId}\0${pinned ? "1" : "0"}\0${normalizedTitle ?? ""}`;
    if (syncKey === (pendingBackendTitleSync?.syncKey ?? lastSyncedBackendTitleKey)) return;
    if (pinned || pinned !== lastSyncedBackendPinned) {
      if (backendTitleSyncTimer !== null) {
        clearTimeout(backendTitleSyncTimer);
        backendTitleSyncTimer = null;
      }
      pendingBackendTitleSync = null;
      sendBackendTitleSync({ sessionId, title: normalizedTitle, userNamed: pinned, syncKey });
      return;
    }
    pendingBackendTitleSync = {
      sessionId,
      title: normalizedTitle,
      userNamed: false,
      syncKey,
    };
    if (backendTitleSyncTimer === null) {
      backendTitleSyncTimer = setTimeout(flushBackendTitleSync, BACKEND_TITLE_SYNC_DEBOUNCE_MS);
    }
  });

  /** Keep cross-surface placement metadata (active focus, split slot, urgent attention) synchronized. */
  $effect(() => {
    lifecycle?.setPlacement({
      isActive,
      splitSlot,
      attention: attentionLabel,
    });
  });

  /**
   * Scrollback follows its setting on live sessions too. Lowering it trims the
   * oldest rows at once, which is the point of lowering it. A released ended
   * session sits at this same value (`releaseEndedScrollback`), and raising
   * it does not bring trimmed rows back.
   */
  // A number, so only a changed limit re-runs the effect, not every write.
  const scrollbackSetting = $derived(terminalScrollbackFor({ launcher, taskRunId }, $interfaceStore));
  $effect(() => {
    const rows = scrollbackSetting;
    if (term && term.options.scrollback !== rows) term.options.scrollback = rows;
  });

  /**
   * Silent kernel socket-table radar (`cmd_terminal_listening_ports`): catches
   * loopback dev servers that omit URL stdout lines while onscreen, and stops
   * immediately once `devServerUrl` is populated or the pane hides/exits.
   */
  $effect(() => {
    const canProbe =
      Boolean(onscreen) &&
      !exited &&
      !devServerUrl &&
      Boolean(startedIn) &&
      Boolean(nativeSessionId) &&
      $hostPlatform.browser_sessions;
    if (!canProbe) return;
    const sessionId = nativeSessionId;
    return untrack(() => {
      let cancelled = false;
      let inFlight = false;
      const stopTimer = createAdaptiveTimer(() => {
        if (cancelled || disposed || exited || devServerUrl || inFlight || nativeSessionId !== sessionId) return;
        // A shell idle at its prompt has no server to find: see portRadarGate.
        if (!portGate.due(Date.now())) return;
        inFlight = true;
        portGate.probed(Date.now());
        void invoke<number[]>("cmd_terminal_listening_ports", { sessionId })
          .then((ports) => {
            if (cancelled || disposed || exited || devServerUrl || nativeSessionId !== sessionId) return;
            if (Array.isArray(ports)) devServerUrl = devServer.answer(ports);
          })
          .catch(() => {})
          .finally(() => {
            inFlight = false;
          });
      }, 3_000);
      return () => {
        cancelled = true;
        stopTimer();
      };
    });
  });

  let devServerAskInFlight = false;
  /**
   * Asks the radar now which ports the session listens on: for a hint just
   * printed, or whether the chip's server still listens, so a chip for a
   * server that stopped comes down (`devServerPreview`). A failed ask
   * changes nothing: only an answer can take the chip down.
   */
  function askDevServerRadar(options: { commandEnded?: boolean } = {}) {
    const sessionId = nativeSessionId;
    if (!sessionId || devServerAskInFlight || disposed || exited || !$hostPlatform.browser_sessions) return;
    devServerAskInFlight = true;
    void invoke<number[]>("cmd_terminal_listening_ports", { sessionId })
      .then((ports) => {
        if (disposed || exited || nativeSessionId !== sessionId || !Array.isArray(ports)) return;
        devServerUrl = devServer.answer(ports, options);
      })
      .catch(() => {})
      .finally(() => {
        devServerAskInFlight = false;
      });
  }

  /** While the chip is up, undismissed and on screen, its server is checked on a slow cadence of its own. */
  $effect(() => {
    if (!devServerUrl || devServerUrl === dismissedDevServerUrl || !onscreen || !nativeSessionId || !$hostPlatform.browser_sessions) return;
    return untrack(() => createAdaptiveTimer(() => askDevServerRadar(), DEV_SERVER_RECHECK_MS));
  });

  /**
   * An ended session nobody is looking at does not keep its scrollback.
   * The last screen stays in the viewport. Coming back on screen puts the
   * scrollback back: at once from the in-memory ANSI snapshot when it is
   * still cached, otherwise from the host's saved transcript
   * (`readSavedTranscript`), falling back to the plain-text tail or to the
   * screen the trim kept. Each of those replaces the kept screen rather than
   * being appended to it. A live session, hidden or not, is not touched.
   * The release restores the scrollback setting once the trim is done; it is
   * read untracked, so a settings change does not re-run the release.
   *
   * The release waits for xterm to read what it was already given. The exit
   * hook writes the last output and the session-closed line in the task that
   * sets `exited`, and this effect runs before xterm's timer reads them: a
   * snapshot taken here would replay without the end of the session. A tab
   * that comes back before that read was never trimmed, and is left alone.
   */
  const endedHydrator = createEndedHydrator();
  let endedReleased = false;
  let endedReplayed = false;
  /** The scrollback was dropped and has not been put back. */
  let endedTrimmed = false;
  /** Counts releases and returns, so a release that waited on xterm knows it was overtaken. */
  let endedRelease = 0;
  let endedExitBanner: string | null = null;
  $effect(() => {
    const release = shouldReleaseEndedBuffer(exited ? "exited" : "running", onscreen);
    const current = term;
    const id = tabId;
    // The Rust engine packs its history as it goes: an ended session has nothing to give back.
    if (!current || current instanceof RustTerminal) return;
    untrack(() => {
      if (release) {
        // Once per release. Each call is a real trim, and one made after the
        // hidden dock was fitted to a sliver would discard the wrapped rows
        // above that sliver, which reflow back onto the last screen.
        if (endedReleased) return;
        const wasHydrating = endedHydrator.isHydrating();
        endedHydrator.invalidate();
        endedReleased = true;
        endedReplayed = false;
        const turn = ++endedRelease;
        // Queued behind the exit hook's last output and banner, and behind a
        // replay still being read: the capture sees all of it.
        afterPendingWrites(current, () => {
          if (turn !== endedRelease || disposed || term !== current || !exited || onscreen) return;
          // Hidden again while the host read was still out: xterm holds only
          // the kept screen, and caching that would stop the next return from
          // asking the host again.
          if (!wasHydrating) {
            if (serializeAddon) scrollbackSnapshots.capture(id, () => serializeAddon!.serialize());
            const tail = clipEndedTail(retainedOutput());
            if (tail) rememberEndedTail(id, tail);
          }
          releaseEndedScrollback(current, scrollbackSetting);
          endedTrimmed = true;
        });
        return;
      }
      if (!endedReleased || endedReplayed) return;
      endedReplayed = true;
      endedReleased = false;
      endedRelease += 1;
      // A restart or resume cleared the screen on purpose; the old snapshot
      // and tail are not this session's output.
      if (!exited) { endedTrimmed = false; endedHydrator.clearForRestart(id); return; }
      // Back before the release got to trim: the scrollback is still there.
      if (!endedTrimmed) return;
      const sessionId = nativeSessionId;
      void endedHydrator.restore({
        tabId: id,
        term: current,
        sessionId,
        runId: linkedRunId,
        exitBanner: endedExitBanner,
        isActive: () => !disposed && exited && onscreen && term === current && nativeSessionId === sessionId,
        // The reset disposes every marker: the blocks and decorations that
        // stand on them go with it, as they do when a session restarts. A
        // host transcript carries the OSC 133 marks and builds them again;
        // a snapshot or a tail does not, and comes back without them.
        onReset() {
          commandDecorations.clear();
          commandBlocks.clear();
          hasCompletedBlock = false;
          searchKey = null;
        },
        // Old output: its clipboard writes and frame probes are not done again.
        onReplay(active) { if (term === current) { replaying = active; endedReplaying = active; } },
      }).then((result) => {
        // An abandoned read put nothing back: the next return asks again.
        if (result.kind !== "aborted" && term === current) endedTrimmed = false;
      });
    });
  });

  /**
   * Text size is one setting, so every open terminal follows it — not only
   * the tab that changed it and the tabs opened afterwards.
   */
  $effect(() => {
    const size = clampTerminalFontSize(fontSizeSetting);
    untrack(() => {
      if (size === fontSize) return;
      fontSize = size;
      if (term) term.options.fontSize = size;
      // Every session that has a box, on screen or not active: a split's
      // second half keeps its box when the font changes, so only this refits
      // it. A hidden one is skipped by `fitNow` and fitted when it is shown.
      refitAfterMetricsChange();
    });
  });

  /**
   * A window moved to a display with another pixel ratio keeps its CSS box,
   * so the resize observer stays silent while xterm rebuilds its cell metrics
   * and glyph atlas underneath an unchanged grid. Measure again, then clear
   * the atlas (a no-op on the DOM renderer) so no glyph is drawn from the old
   * display's raster.
   */
  $effect(() => {
    // A session with no box has nothing to redraw; the atlas call full-refreshes.
    const stop = watchDevicePixelRatio(() => fits.settle(() => { if (hasRenderedBox(container)) term?.clearTextureAtlas(); cellSizeWatch(); }, "dpr"));
    return () => {
      stop();
      fits.cancel();
    };
  });

  /** Theme flips re-resolve the palette from CSS variables. */
  $effect(() => {
    $themeStore;
    applyTheme();
  });

  /**
   * Nothing else moves focus into the bypass prompt, so a keyboard user would
   * keep typing into a grid with no PTY behind it. Only the tab being looked
   * at takes it: a background dock tab can wait on the same prompt. This is
   * the moment the prompt first appears; every later return to the tab goes
   * through `reveal()`, which makes the same choice.
   */
  $effect(() => {
    if (!awaitingAcknowledgement || !active) return;
    void tick().then(() => {
      if (awaitingAcknowledgement && active) declineButton?.focus({ preventScroll: true });
    });
  });

  /**
   * A hidden container has no size, so xterm cannot lay out while inactive.
   * Becoming active is therefore the moment to refit — the ResizeObserver
   * fires too, but only once the browser has recomputed layout, and the
   * terminal must not paint a stale grid in between.
   */
  $effect(() => {
    if (active) reveal();
    // A hover label left over from before the switch names a link the pointer
    // is no longer on, in a tab that may not even be visible.
    else hoverLink(null);
  });

  $effect(() => {
    query;
    caseSensitive;
    if (!findOpen || !active) return;
    const timer = setTimeout(() => runFind(false, true), 120);
    return () => clearTimeout(timer);
  });

  /**
   * Tells the notifier whether the user can see this session.
   *
   * Reported from here rather than from the panel because only this component
   * knows the backend id, and only after the PTY has started. Before that
   * there is nothing to report and nothing that could notify.
   */
  $effect(() => {
    const visible = onscreen;
    if (!nativeSessionId) return;
    terminalAttendance.report(nativeSessionId, visible);
  });

  const liveActivity = $derived(activePtyId ? $sessionActivity.get(activePtyId) : undefined);
  const plainShell = $derived(
    isPlainShell({ launcher, customLauncher: Boolean(customLauncher), attached: Boolean(attachSessionId), program: shellPath }),
  );
  /** The command bar waits while an agent started inside the shell is asking something. */
  const commandHoldReason = $derived(
    commandBarHold({
      blocking: isBlockingAttention(liveActivity?.attention),
      oscBlocked: attentionLabel?.startsWith("Needs input") ?? false,
    }),
  );
  /** The prompt box waits while the agent is asking something (`composerHold`). */
  const composerHoldReason = $derived(
    launcher === "shell"
      ? null
      : composerHold(launcherLabel(launcher), {
          blocking: isBlockingAttention(liveActivity?.attention),
          oscBlocked: attentionLabel?.startsWith("Needs input") ?? false,
        }),
  );
  const effectiveProviderSessionId = $derived(
    liveActivity?.providerSessionId ?? (hostedId && hostedId !== AGY_CONTINUE_SENTINEL ? hostedId : null),
  );

  /** Raises the pill for `wake` and re-arms the single-shot auto-wake. */
  function showPeerWake(wake: PeerWake) {
    peerInboxGeneration += 1;
    peerInboxArrivedAt = Date.now();
    peerInboxPending = true;
    peerInboxSender = peerWakeSender(wake);
  }

  /**
   * The wake event is transient: a tab that was unmounted, or a window that was
   * hibernated, never saw it. The backend keeps each wake until the mailbox
   * claims it, so ask for what is waiting once this tab knows its terminal id,
   * and again when its conversation id arrives.
   */
  $effect(() => {
    if (launcher !== "agy") return;
    const sessionId = activePtyId;
    const providerSessionId = effectiveProviderSessionId;
    if (!sessionId || !isTauri()) return;
    untrack(() => {
      void fetchPeerInboxPending(sessionId, providerSessionId, workPath)
        .then((pending) => {
          if (disposed) return;
          // Only ever turns the toggle on: a kickoff session starts armed even
          // when its record has not caught up.
          if (pending.autoWake === true) peerAutoWake = true;
          const wake = newestWakeFor(pending, { sessionId, providerSessionId });
          if (wake && !peerInboxPending && !peerDelivering) showPeerWake(wake);
        })
        .catch(() => {});
    });
  });

  /** A person's click: flip the toggle and store it on the peer record, or put it back. */
  async function togglePeerAutoWake(): Promise<void> {
    const sessionId = activePtyId;
    const next = !peerAutoWake;
    peerAutoWake = next;
    if (!sessionId) return;
    try {
      await persistPeerAutoWake(workPath, sessionId, next);
    } catch (err: unknown) {
      if (disposed) return;
      peerAutoWake = !next;
      warning = describeError(err, "terminal");
    }
  }

  function dismissPeerInbox() {
    peerInboxPending = false;
    if (peerFallbackTimer) { clearTimeout(peerFallbackTimer); peerFallbackTimer = null; }
  }

  async function deliverPeerInbox(fromAutoWake: boolean): Promise<void> {
    const sessionId = nativeSessionId;
    const providerSessionId = effectiveProviderSessionId;
    if (!sessionId || !providerSessionId || peerDelivering || disposed) return;
    if (fromAutoWake) peerAutoWakeAttemptedGen = peerInboxGeneration;
    peerDelivering = true;
    try {
      const delivered = await invoke<boolean>("cmd_terminal_deliver_peer", {
        sessionId,
        providerSessionId,
      });
      if (disposed) return;
      if (!delivered) {
        peerInboxPending = false;
        return;
      }
      if (peerFallbackTimer) clearTimeout(peerFallbackTimer);
      peerFallbackTimer = setTimeout(() => {
        peerFallbackTimer = null;
        // Single-shot per inboxGeneration: if PreInvocation did not fire within
        // 5s (e.g. a modal was open), keep manual [Deliver] on screen.
      }, 5_000);
    } catch (err: unknown) {
      if (!fromAutoWake && !disposed) warning = describeError(err, "terminal");
    } finally {
      peerDelivering = false;
    }
  }

  /**
   * Bind Antigravity's dynamically discovered `conversationId` (`SessionStart` /
   * `PreInvocation` -> `alerts::bridge` -> `sessionActivity`) to either the
   * owned workbench `external_terminal` run or `hostedClaude` so resume and A2A
   * delivery use `--conversation <uuid>`.
   */
  $effect(() => {
    if (launcher !== "agy") return;
    const ptyId = activePtyId;
    const discovered = liveActivity?.providerSessionId ?? null;
    if (!ptyId || !discovered) return;
    untrack(() => {
      if (taskRunId) {
        if (boundRunThreadId === discovered) return;
        boundRunThreadId = discovered;
        void bindTerminalRunThread(taskRunId, ptyId, discovered).catch(() => {});
        return;
      }
      if (hostedId !== discovered) {
        hostedId = discovered;
        hostedLive = true;
        // The same record the `SessionStart` meta event writes
        // (`subscribeAgentMeta` above): one store method, two discoveries.
        hostedClaude.bindAgentMeta({
          terminalId: ptyId,
          sessionId: discovered,
          provider: "agy",
          repoPath: workPath,
          startDir: startDir ?? null,
          mode: permissionMode,
          artifactDir: agentArtifactDir,
        });
      }
    });
  });

  /**
   * Clear the peer inbox overlay once `PreInvocation` (`prompt_submitted`)
   * confirms `agy` actually started a turn after the message arrived.
   */
  $effect(() => {
    if (!peerInboxPending) return;
    const submittedAt = liveActivity?.lastPromptSubmittedAt ?? 0;
    if (peerInboxArrivedAt > 0 && submittedAt >= peerInboxArrivedAt) {
      untrack(() => {
        peerInboxPending = false;
        if (peerFallbackTimer) { clearTimeout(peerFallbackTimer); peerFallbackTimer = null; }
      });
    }
  });

  /**
   * Verdict 2 5-invariant quiescent auto-wake: armed only when toggled On or
   * spawned unattended via `waylode_kickoff_agent`.
   */
  $effect(() => {
    if (peerWakeTimer) { clearTimeout(peerWakeTimer); peerWakeTimer = null; }
    if (
      !launcher ||
      !peerInboxPending ||
      !peerAutoWake ||
      exited ||
      spawning ||
      !activePtyId ||
      !effectiveProviderSessionId ||
      peerAutoWakeAttemptedGen >= peerInboxGeneration
    ) {
      return;
    }
    const act = liveActivity;
    if (!act || !act.fullyIdle || act.dirtyPrompt) return;
    const now = Date.now();
    const waitInput = act.lastInputAt == null ? 0 : Math.max(0, PEER_QUIESCENCE_MS - (now - act.lastInputAt));
    const waitOutput = act.lastOutputAt == null ? 0 : Math.max(0, PEER_QUIESCENCE_MS - (now - act.lastOutputAt));
    const delay = Math.max(waitInput, waitOutput);
    const sessionId = activePtyId;
    const gen = peerInboxGeneration;
    peerWakeTimer = setTimeout(() => {
      peerWakeTimer = null;
      if (disposed || !peerInboxPending || !peerAutoWake || peerInboxGeneration !== gen) return;
      void (async () => {
        try {
          const context = parseTerminalContext(
            await invoke<unknown>("cmd_terminal_context", { sessionId }),
          );
          if (disposed) return;
          const fresh = get(sessionActivity).get(sessionId);
          if (
            canAutoWakePeerInbox({
              autoWake: peerAutoWake,
              activity: fresh,
              foregroundProcess: context?.process ?? null,
              inboxGeneration: peerInboxGeneration,
              attemptedGeneration: peerAutoWakeAttemptedGen,
              now: Date.now(),
            })
          ) {
            await deliverPeerInbox(true);
          }
        } catch {
          // Leave the manual [Deliver] pill intact if context inspection fails.
        }
      })();
    }, delay);
    return () => {
      if (peerWakeTimer) { clearTimeout(peerWakeTimer); peerWakeTimer = null; }
    };
  });

  /**
   * WebGL while attended: the same `onscreen` the notifier is told. A hidden
   * tab, a collapsed dock or another repository's dock keeps its warm context
   * only through a bounded hold and gives it up when another session needs the
   * slot; turning the setting off releases it at once. See
   * `terminal/gpuRenderer.ts` for the cap, the hold and the loss budget.
   */
  $effect(() => {
    const enabled = gpuSetting;
    const want = opened && (onscreen || warming) && enabled;
    if (term instanceof RustTerminal) {
      if (enabled) term.setShown(onscreen);
      else untrack(() => { void fallBackToXterm("GPU drawing was turned off", true); });
    }
    untrack(() => gpu?.sync(want, enabled));
  });
</script>

{#snippet reconnectButton()}
  <button type="button" class="gp-btn" data-size="sm" data-testid="terminal-reconnect-runner" onclick={() => void reconnectRunner()} disabled={runnerReconnecting} title="Attach to this session on its runner again">
    <RotateCw size={12} class={runnerReconnecting ? "animate-spin" : ""} /> Reconnect
  </button>
{/snippet}

<div class="h-full w-full flex flex-col min-h-0 min-w-0">
  <!-- Mounted from the start, so the text that lands in it later is announced;
       a status inserted together with its words is mostly left unread. The
       visible row below is hidden from assistive technology to match. -->
  <span class="sr-only" role="status" aria-live="polite" data-terminal-announcer>{statusAnnouncement}</span>
  <div class="flex-1 min-h-0 relative p-2">
    <!-- `isolate`: xterm stacks its own layers with z-indexes (WebGL's
         full-size link canvas is z-index 2). Contained here, none of them can
         rise above the overlays below; uncontained, that canvas took every
         click meant for "Start this session". -->
    <div
      bind:this={container}
      class="h-full w-full bg-surface overflow-hidden isolate"
      data-terminal-session
      data-renderer={renderer}
    ></div>
    {#if copyModeOverlay}
      <div
        aria-hidden="true"
        data-terminal-copy-marks
        class="absolute pointer-events-none"
        style="z-index: {LAYERS.SCROLL_CUE}; left: {copyModeOverlay.left}px; top: {copyModeOverlay.top}px"
      >
        {#each copyModeOverlay.marks as mark (`${mark.row}:${mark.cursor}`)}
          <div
            data-terminal-copy-mark={mark.cursor ? "cursor" : "selection"}
            class="absolute {mark.cursor ? 'bg-accent/60 outline outline-1 outline-accent' : 'bg-accent/30'}"
            style="left: {mark.col * copyModeOverlay.cellW}px; top: {mark.row * copyModeOverlay.cellH}px; width: {mark.cols * copyModeOverlay.cellW}px; height: {copyModeOverlay.cellH}px"
          ></div>
        {/each}
      </div>
    {/if}
    <!-- Rows that used to sit above the grid (a warning, the stalled-input note, Find) float over its
         top edge instead. A row in the column changes the grid's height, and every height change is a
         PTY resize (SIGWINCH), so a program that repaints on one would repaint when a note appeared or
         retracted. The layer takes no pointer events itself, so the terminal below stays interactive. -->
    <div
      data-terminal-overlays
      style="z-index: {LAYERS.SCROLL_CUE}"
      class="absolute top-1 inset-x-3 flex flex-col items-end gap-1 pointer-events-none *:pointer-events-auto"
    >
      {#if copyMode.active}
        <div data-terminal-copy-mode class="gp-card flex gap-2 items-center text-meta text-accent px-3 py-1 bg-surface shadow-lg w-fit max-w-[min(28rem,100%)]">
          <span role="status" class="font-semibold whitespace-nowrap">
            Copy mode{copyMode.selectionKind === "char" ? " · Visual" : copyMode.selectionKind === "line" ? " · Line" : ""}
          </span>
          <span class="text-micro text-textMuted min-w-0 truncate tabular-nums">
            L{copyMode.cursor.row + 1}:C{copyMode.cursor.col + 1} · hjkl or arrows · v/V select · y copy · q exit
          </span>
          <button type="button" aria-label="Exit copy mode" class="gp-icon-btn" onclick={() => { exitCopyMode(); term?.focus(); }}><X size={12} /></button>
        </div>
      {/if}
      {#if warning}
        <!-- Compact like the find bar: capped at 28rem or the grid's width, whichever is less, and anchored
             to the corner. An unbreakable word (a URL) breaks anywhere rather than setting the card's
             minimum width, so a narrow pane never clips it. -->
        <div role="status" data-terminal-warning class="gp-card flex gap-2 items-start text-meta text-warn px-3 py-1 bg-surface shadow-lg w-fit max-w-[min(28rem,100%)]">
          <span class="flex-1 min-w-0 line-clamp-3 [overflow-wrap:anywhere]" title={warning}>{warning}</span>
          <button type="button" aria-label="Dismiss terminal message" class="gp-icon-btn" onclick={() => (warning = null)}><X size={12} /></button>
        </div>
      {/if}
      {#if slowInput}
        <div role="status" data-terminal-slow-input class="gp-card text-meta text-warn px-3 py-1 bg-surface shadow-lg w-fit max-w-[min(28rem,100%)] line-clamp-3 [overflow-wrap:anywhere]" title={slowInput}>{slowInput}</div>
      {/if}
      {#if engineNote}
        <div role="status" data-terminal-engine-note class="gp-card flex gap-2 items-start text-meta text-warn px-3 py-1 bg-surface shadow-lg w-fit max-w-[min(28rem,100%)]">
          <span class="flex-1 min-w-0 [overflow-wrap:anywhere]">{engineNote}</span>
          <button type="button" aria-label="Dismiss engine message" class="gp-icon-btn" onclick={() => (engineNote = null)}><X size={12} /></button>
        </div>
      {/if}
      {#if engineSilent}
        <div
          role="group"
          aria-label="Terminal not answering"
          data-terminal-engine-silent
          class="gp-card flex flex-wrap gap-2 items-center text-meta text-warn px-3 py-1 bg-surface shadow-lg w-fit max-w-[min(28rem,100%)]"
        >
          <span role="status">The terminal engine isn't answering. Your program keeps running. Switching loses older output.</span>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => { if (term instanceof RustTerminal) giveUpRustEngine(term.id); }}>Switch engine</button>
        </div>
      {/if}
      {#if osc52Asking}
        <!-- A clipboard request floats with the other notes: as a row it would take grid height and resize the PTY. -->
        <div
          role="group"
          aria-label="Clipboard write request"
          data-testid="terminal-osc52-ask"
          data-waylode-protected="true"
          class="gp-card flex flex-wrap gap-2 items-center text-meta text-warn px-3 py-1 bg-surface shadow-lg w-fit max-w-[min(28rem,100%)]"
        >
          <span class="min-w-0 [overflow-wrap:anywhere]">A program in this tab that is not a local agent wants to copy text to your clipboard.</span>
          <button type="button" class="gp-btn py-0.5! px-2! text-xs!" data-testid="terminal-osc52-allow" onclick={() => osc52Gate.answer("allow")}>Allow for this tab</button>
          <button type="button" class="gp-btn py-0.5! px-2! text-xs!" data-testid="terminal-osc52-deny" onclick={() => osc52Gate.answer("deny")}>Block for this tab</button>
        </div>
      {/if}
      {#if findOpen}
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <!-- Justified: Enter/Escape bubble from the input and search buttons, retaining their ordinary focus order. -->
        <div class="gp-card flex items-center gap-1.5 px-3 h-9 bg-surface shadow-lg w-full max-w-md" role="search" aria-label="Find in terminal" onkeydown={handleFindKey}>
          <Search size={13} class="text-textMuted shrink-0" />
          <input bind:this={findInput} bind:value={query} maxlength={SEARCH_QUERY_LIMIT} aria-label="Find in terminal output" placeholder="Find in terminal…" class="min-w-0 w-48 flex-1 bg-transparent text-textPrimary text-xs outline-none" />
          <span role="status" class="text-micro text-textMuted whitespace-nowrap tabular-nums">{query ? terminalSearchSummary(resultIndex, resultCount) : ""}</span>
          <button type="button" class="gp-icon-btn text-meta!" class:text-accent={caseSensitive} aria-label="Match case" aria-pressed={caseSensitive} title="Match case" onclick={() => (caseSensitive = !caseSensitive)}>Aa</button>
          <button type="button" class="gp-icon-btn" aria-label="Previous match" title="Previous match (Shift+Enter)" disabled={!query} onclick={() => runFind(true)}><ChevronUp size={13} /></button>
          <button type="button" class="gp-icon-btn" aria-label="Next match" title="Next match (Enter)" disabled={!query} onclick={() => runFind()}><ChevronDown size={13} /></button>
          <button type="button" class="gp-icon-btn" aria-label="Close find" title="Close find (Esc)" onclick={closeFind}><X size={13} /></button>
        </div>
      {/if}
    </div>
    {#if scrolledBack}
      <button type="button" class="gp-btn absolute bottom-3 right-5 text-meta! shadow-lg" data-size="sm" onclick={scrollToLatest}><ArrowDownToLine size={12} /> Latest output</button>
    {/if}
    {#if peerInboxPending && launcher && !exited}
      <div
        role="status"
        data-testid="terminal-peer-inbox-pill"
        style="z-index: {LAYERS.SCROLL_CUE}"
        class="gp-card absolute top-3 right-5 flex items-center gap-1.5 bg-surface/95 px-2.5 py-1.5 text-xs text-textPrimary shadow-lg"
      >
        <span class="truncate max-w-56">
          {peerInboxSender ? `Peer message from ${peerInboxSender}` : "Peer message waiting"}{peerInboxGeneration > 1 ? ` · ${peerInboxGeneration} unread` : ""}
        </span>
        <button
          type="button"
          class="gp-btn py-0.5! px-2! text-xs!"
          disabled={peerDelivering || !effectiveProviderSessionId}
          onclick={() => void deliverPeerInbox(false)}
        >
          Deliver
        </button>
        <button
          type="button"
          class="gp-btn py-0.5! px-2! text-xs!"
          aria-pressed={peerAutoWake}
          onclick={() => void togglePeerAutoWake()}
        >
          {peerAutoWake ? "Auto-wake: On" : "Auto-wake: Off"}
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Dismiss peer message notice"
          onclick={dismissPeerInbox}
        >
          <X size={12} />
        </button>
      </div>
    {/if}
    {#if awaitingAcknowledgement}
      <!-- Covers the grid rather than sitting beside it: nothing has spawned,
           and an empty terminal next to a notice reads as a session that
           started and printed nothing. -->
      <div
        data-terminal-acknowledge
        data-waylode-protected="true"
        style="z-index: {LAYERS.MODAL}"
        class="absolute inset-2 bg-surface/95 flex flex-col items-center justify-center gap-2 px-6 text-center"
        role="alertdialog"
        aria-labelledby="gp-bypass-title-{tabId}"
        aria-describedby="gp-bypass-body-{tabId}"
      >
        <AlertTriangle size={18} class="text-warn shrink-0" aria-hidden="true" />
        <span id="gp-bypass-title-{tabId}" class="text-textPrimary text-xs font-medium">
          Start {launcherLabel(launcher)} with no permission checks?
        </span>
        <p id="gp-bypass-body-{tabId}" class="text-textMuted text-meta leading-snug max-w-sm">
          Your saved default for {launcherLabel(launcher)} is
          <span class="text-textPrimary">{PERMISSION_LABELS.bypass.label}</span>. This session will
          run without permission prompts and without a sandbox, in
          <span class="font-mono">{workPath.split(/[\\/]/).pop()}</span>. Waylode asks every time
          rather than remembering the answer.
        </p>
        <div class="flex items-center gap-2 mt-1">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="bypass-acknowledge"
            onclick={acknowledgeBypass}
          >
            Start this session
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="bypass-decline"
            bind:this={declineButton}
            onclick={declineBypass}
          >
            Use {PERMISSION_LABELS.ask.label.toLowerCase()} instead
          </button>
        </div>
      </div>
    {/if}
  </div>
  {#if launcher !== "shell" && $interfaceStore.terminalAgentComposer}
    <!-- Outside `container`: the session's paste and key capture listen there,
         and this field's own typing and pasting must stay in the field. -->
    <AgentComposer
      agentLabel={launcherLabel(launcher)}
      disabled={exited}
      hold={composerHoldReason}
      submit={submitPrompt}
      onLeave={() => term?.focus()}
    />
  {:else if screenReaderSetting && plainShell}
    <!-- Outside `container`: keeps typing, cursor navigation, and text
         expansion inside a real input control rather than xterm's empty
         helper textarea, with a direct-input bypass for full-screen TUIs. -->
    <AccessibleTerminalInput
      disabled={exited || spawning}
      hold={commandHoldReason}
      onSubmit={submitAccessibleCommand}
      onFocusTerminal={() => term?.focus()}
    />
  {/if}
  {#if error || exited || spawning || shellPath || hoveredLink || renderer === "reset" || renderer === "lost" || startNotice}
    <!-- One fixed-height status row: spawn/error/exited/info content swaps
         inside it, so the terminal's box never resizes (and the
         ResizeObserver never refits) merely because the text rotated. -->
    <!-- An error is the one row that must show its whole message, so it lets
         the height go (inline style beats h-8); every other row stays fixed. -->
    <div
      data-terminal-status
      class="shrink-0 min-w-0 flex items-center gap-2 px-4 h-8"
      style:height={error && !spawning ? "auto" : undefined}
      style:min-height={error && !spawning ? "2rem" : undefined}
      style:padding-block={error && !spawning ? "0.25rem" : undefined}
    >
      {#if spawning}
        <LoaderCircle size={13} class="animate-spin text-accent shrink-0" />
        <span aria-hidden="true" class="text-textMuted text-meta">{startingLabel}</span>
      {:else if error}
        <AlertCircle size={13} class="text-danger shrink-0" />
        <span role="alert" class="text-danger flex-1 min-w-0 break-words whitespace-pre-wrap max-h-24 overflow-y-auto text-meta">{trustNeeded
          ? "This repository is not trusted for terminals and agents. Git and Waylode's read tools work here; starting a session in it needs your approval."
          : error}</span>
        {#if trustNeeded}
          <button type="button" class="gp-btn" data-size="sm" data-testid="terminal-trust-repository" onclick={() => void trustAndRestart()}>
            Trust this repository
          </button>
        {:else if preflightBlocked}
          <button type="button" class="gp-btn" data-size="sm" data-testid="terminal-override-preflight" onclick={() => { overridePreflightConflicts = true; preflightBlocked = false; restart(); }}>
            Override &amp; launch anyway
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={restart}>
            <RotateCw size={12} /> Try again
          </button>
        {:else if runnerSessionId && runnerDetached}
          {@render reconnectButton()}
        {:else}
          <button type="button" class="gp-btn" data-size="sm" onclick={restart}>
            <RotateCw size={12} /> {taskRunId ? "Reconnect run" : "Try again"}
          </button>
        {/if}
      {:else if exited}
        <span aria-hidden="true" class="text-textMuted flex-1 text-meta">{endedLabel}</span>
        {#if linkedRunId}
          <!-- The task details are where a new run starts, so the way
               there is here rather than only named in a tooltip. -->
          <button type="button" class="gp-btn" data-size="sm" data-testid="terminal-open-task" onclick={() => void openOwnTask()}>
            Open task
          </button>
        {/if}
        {#if transcriptNote}
          <span class="text-textMuted text-meta" data-testid="terminal-resume-unavailable">{transcriptNote}</span>
        {/if}
        {#if resumeOffer}
          <button type="button" class="gp-btn" data-size="sm" data-testid="terminal-resume-claude" onclick={() => void resumeEnded()} title={launcher === "agy" ? (resumeOffer === AGY_CONTINUE_SENTINEL ? "Resume Antigravity's latest conversation in this workspace with --continue" : "Resume this Antigravity conversation with --conversation, in the same directory and permission mode") : launcher === "codex" ? "Resume this Codex conversation with codex resume, in the same directory and permission mode" : "Resume this Claude Code conversation with --resume, in the same directory and permission mode"}>
            <RotateCw size={12} /> Resume
          </button>
        {/if}
        {#if runnerSessionId}
          {@render reconnectButton()}
        {/if}
        <button type="button" class="gp-btn" data-size="sm" onclick={restart} disabled={!!taskRunId || runnerAdopted} title={taskRunId ? "Start a new run from the task details." : runnerAdopted ? RUNNER_NO_RESTART : "Restart this terminal"}>
          <RotateCw size={12} /> Restart
        </button>
      {:else if startNotice}
        <LoaderCircle size={13} class="animate-spin text-accent shrink-0" />
        <span aria-hidden="true" class="text-textMuted flex-1 min-w-0 truncate text-meta" data-terminal-start-notice={startNotice} title={startNoticeLabel}>{startNoticeLabel}</span>
        {#if startNotice === "blank" && launcher === "shell" && !taskRunId && !runnerAdopted}
          <button type="button" class="gp-btn" data-size="sm" onclick={restart} title="End this shell and start a new one">
            <RotateCw size={12} /> Restart
          </button>
        {/if}
      {:else if hoveredLink}
        <!-- Same row, so revealing a link target never resizes the grid. -->
        <ExternalLink size={11} class="text-accent shrink-0" aria-hidden="true" />
        <!-- The path is cut first, then the host, from its left: its end says whose site it is, and "…" that there is more. -->
        <span data-terminal-link class="flex flex-1 min-w-0 text-micro text-textMuted" title={hoveredLink.title}>
          <span class="flex shrink-0 max-w-full"><span class="shrink-0">{hoveredLink.before}</span><span use:cutStart={hoveredLink.host} data-cut class="flex min-w-0 data-[cut]:before:content-['…'] before:shrink-0"><span data-cut-box class="flex min-w-0 justify-end overflow-clip"><bdi dir="ltr" class="shrink-0 whitespace-nowrap">{hoveredLink.host}</bdi></span></span></span><span class="flex-1 min-w-0 truncate">{hoveredLink.after}</span>
        </span>
      {:else}
        {@const liveSubdir = activeCwdSubdir ?? startDir ?? ""}
        <span class="w-1.5 h-1.5 rounded-full {lastExitCode !== null && lastExitCode !== 0 ? 'bg-danger' : 'bg-ok'} shrink-0" aria-hidden="true"></span>
        <span class="text-micro text-textMuted font-mono truncate" title={`${shellPath} · Working directory ${liveSubdir ? `${workPath}/${liveSubdir}` : (startedIn || workPath)}`}>{shellPath.split(/[\\/]/).pop()} · {workPath.split(/[\\/]/).pop()}{liveSubdir ? `/${liveSubdir}` : ""}</span>
        {#if lastExitCode !== null && lastExitCode !== 0}
          <span class="text-micro font-mono text-danger shrink-0" title="Last command exit status">exit {lastExitCode}</span>
        {/if}
        {#if devServerUrl && devServerUrl !== dismissedDevServerUrl && $hostPlatform.browser_sessions}
          {@const previewPort = (() => { try { return new URL(devServerUrl).port; } catch { return ""; } })()}
          <span class="inline-flex items-center gap-0.5 shrink-0">
            <button
              type="button"
              class="gp-btn py-0! px-1.5! text-micro! text-accent border-accent/35 bg-accent/10 flex items-center gap-1"
              data-testid="terminal-dev-server-preview"
              title={`Open ${devServerUrl} in a split browser session`}
              onclick={() => devServerUrl && void terminalLaunchRequests.requestBrowser(repoPath, devServerUrl)}
            >
              <ExternalLink size={10} />
              <span>Preview {previewPort ? `:${previewPort}` : "app"}</span>
            </button>
            <button
              type="button"
              class="gp-icon-btn p-0.5!"
              aria-label="Dismiss preview suggestion"
              title="Dismiss preview suggestion"
              onclick={() => { dismissedDevServerUrl = devServerUrl; }}
            >
              <X size={10} />
            </button>
          </span>
        {/if}
        {#if agentArtifactDir}
          <button
            type="button"
            class="gp-btn py-0! px-1.5! text-micro! text-accent border-accent/35 bg-accent/10 flex items-center gap-1 shrink-0"
            data-testid="terminal-open-agent-plan"
            title="Open this agent's active Markdown plan or artifact beside the terminal"
            onclick={() => void openAgentArtifact()}
          >
            <FileText size={10} />
            <span>Open plan</span>
          </button>
        {/if}
      {/if}
      {#if copiedLabel}
        <span data-testid="terminal-copied-flash" class="inline-flex items-center gap-1 text-micro text-ok shrink-0 whitespace-nowrap">
          <Check size={11} aria-hidden="true" />
          <span>{copiedLabel}</span>
        </span>
      {/if}
      {#if renderer === "reset" || renderer === "lost"}
        <!-- A lost WebGL context is not blank (the DOM renderer is already
             drawing the same rows), but it is slower; say why. -->
        <span
          data-terminal-gpu-note
          class="ml-auto shrink-0 text-micro text-warn whitespace-nowrap"
          title={renderer === "reset"
            ? "The graphics context was lost, for example by a GPU reset or waking from sleep. This terminal draws without the GPU and will try again."
            : "This terminal draws without the GPU: its graphics context was lost repeatedly or couldn't be created. Reopening the tab tries again."}
        >{renderer === "reset" ? "Drawing without GPU after a graphics reset" : "Drawing without GPU"}</span>
      {/if}
      <div class="{renderer === 'reset' || renderer === 'lost' ? '' : 'ml-auto '}flex items-center gap-1 shrink-0" role="group" aria-label="Terminal text size">

        <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Decrease terminal text size" title="Smaller text ({platformChord('⌘−', 'Ctrl+Shift+−', $hostPlatform.os)})" disabled={fontSize <= TERMINAL_FONT_MIN} onclick={() => setFontSize(fontSize - 1)}><Minus size={12} /></button>
        <button type="button" class="text-micro text-textMuted tabular-nums px-1" aria-label="Reset terminal text size" title="Reset text size ({platformChord('⌘0', 'Ctrl+Shift+0', $hostPlatform.os)})" onclick={() => setFontSize(TERMINAL_FONT_DEFAULT)}>{fontSize}px</button>
        <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Increase terminal text size" title="Larger text ({platformChord('⌘+', 'Ctrl+Shift++', $hostPlatform.os)})" disabled={fontSize >= TERMINAL_FONT_MAX} onclick={() => setFontSize(fontSize + 1)}><Plus size={12} /></button>
      </div>
    </div>
  {/if}
</div>

{#if contextMenu && viewportMenuPopover}
  <div
    use:portal={"body"}
    use:popover={viewportMenuPopover}
    out:popoverExit
    data-terminal-viewport-context-menu
    data-testid="terminal-viewport-context-menu"
    class="fixed w-60 max-w-[calc(100vw-16px)] max-h-[min(28rem,calc(100vh-24px))] overflow-y-auto gp-menu gp-pop p-1 text-meta text-textPrimary"
    style="z-index: {LAYERS.MENU}"
    role="menu"
    aria-label="Terminal viewport actions"
    tabindex="-1"
  >
    {#if contextHtmlTarget}
      {@const htmlTarget = contextHtmlTarget}
      <div class="px-2 py-1 text-micro text-textMuted font-mono truncate font-semibold" title={htmlTarget.path}>
        {htmlTarget.path}
      </div>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="terminal-ctx-html-preview"
        onclick={() => {
          const target = htmlTarget;
          closeContextMenu(() => { void openContextHtml(target, "preview"); }, { focusTerminal: false });
        }}
      >
        <Eye size={12} class="shrink-0 text-accent" />
        <span>Open as Preview</span>
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="terminal-ctx-html-split"
        onclick={() => {
          const target = htmlTarget;
          closeContextMenu(() => { void openContextHtml(target, "split"); }, { focusTerminal: false });
        }}
      >
        <Columns size={12} class="shrink-0 text-accent" />
        <span>Open Code &amp; Preview</span>
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="terminal-ctx-html-code"
        onclick={() => {
          const target = htmlTarget;
          closeContextMenu(() => { void openContextHtml(target, "code"); }, { focusTerminal: false });
        }}
      >
        <FileCode size={12} class="shrink-0 text-textMuted" />
        <span>Open HTML Code</span>
      </button>
      <div class="gp-menu-sep my-0.5" role="separator"></div>
    {:else if contextSvgTarget}
      {@const svgTarget = contextSvgTarget}
      <div class="px-2 py-1 text-micro text-textMuted font-mono truncate font-semibold" title={svgTarget.path}>
        {svgTarget.path}
      </div>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="terminal-ctx-svg-preview"
        onclick={() => {
          const target = svgTarget;
          closeContextMenu(() => { void openContextSvg(target, "preview"); }, { focusTerminal: false });
        }}
      >
        <Eye size={12} class="shrink-0 text-accent" />
        <span>Open as Preview</span>
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="terminal-ctx-svg-split"
        onclick={() => {
          const target = svgTarget;
          closeContextMenu(() => { void openContextSvg(target, "split"); }, { focusTerminal: false });
        }}
      >
        <Columns size={12} class="shrink-0 text-accent" />
        <span>Open Code &amp; Preview</span>
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="terminal-ctx-svg-code"
        onclick={() => {
          const target = svgTarget;
          closeContextMenu(() => { void openContextSvg(target, "code"); }, { focusTerminal: false });
        }}
      >
        <FileCode size={12} class="shrink-0 text-textMuted" />
        <span>Open SVG Code</span>
      </button>
      <div class="gp-menu-sep my-0.5" role="separator"></div>
    {/if}
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-copy"
      disabled={!hasActiveSelection}
      onclick={() => closeContextMenu(() => { void copySelection(); })}
    >
      <Copy size={12} class="shrink-0" />
      <span>Copy</span>
      <span class="ml-auto text-micro text-textMuted">{platformChord("⌘C", "Ctrl+Shift+C", $hostPlatform.os)}</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-copy-markdown"
      onclick={() => closeContextMenu(() => { void copyAsMarkdown(); })}
    >
      <FileText size={12} class="shrink-0" />
      <span>Copy as Markdown</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-paste"
      onclick={() => void pasteFromContextMenu()}
    >
      <Clipboard size={12} class="shrink-0" />
      <span>Paste</span>
      <span class="ml-auto text-micro text-textMuted">{platformChord("⌘V", "Ctrl+Shift+V", $hostPlatform.os)}</span>
    </button>
    <div class="gp-menu-sep my-0.5" role="separator"></div>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-copy-last-output"
      disabled={!hasCompletedBlock}
      onclick={() => closeContextMenu(() => { void copyLastCommandOutput(); })}
    >
      <Copy size={12} class="shrink-0" />
      <span>Copy Last Command Output</span>
      <span class="ml-auto text-micro text-textMuted">{platformChord("⌘⇧C", "Ctrl+Alt+C", $hostPlatform.os)}</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-copy-last-command"
      disabled={!hasCompletedBlock}
      onclick={() => closeContextMenu(() => { void copyLastCommand(); })}
    >
      <Terminal size={12} class="shrink-0" />
      <span>Copy Last Command</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-select-last-output"
      disabled={!hasCompletedBlock}
      onclick={() => closeContextMenu(() => { selectLastCommandOutput(); })}
    >
      <Check size={12} class="shrink-0" />
      <span>Select Last Command Output</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-copy-all"
      onclick={() => closeContextMenu(() => { void copyOutput(); })}
    >
      <Copy size={12} class="shrink-0" />
      <span>Copy All Retained Output</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-select-all"
      onclick={() => closeContextMenu(() => { term?.selectAll(); hasActiveSelection = Boolean(term?.hasSelection()); })}
    >
      <Check size={12} class="shrink-0" />
      <span>Select All</span>
    </button>
    {#if onSendToAgent || onInsertInNewShell}
      <div class="gp-menu-sep my-0.5" role="separator"></div>
      {#if onSendToAgent}
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="terminal-ctx-send-to-agent"
          disabled={!hasActiveSelection && !hasCompletedBlock}
          onclick={() => closeContextMenu(() => { sendSelectionOrLastOutputToAgent(); })}
        >
          <Send size={12} class="shrink-0" />
          <span>Send Selection / Output to Agent</span>
        </button>
      {/if}
      {#if onInsertInNewShell}
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="terminal-ctx-run-new-shell"
          disabled={!hasActiveSelection && !hasCompletedBlock}
          onclick={() => closeContextMenu(() => { insertSelectionOrLastCommandInNewShell(); })}
        >
          <Terminal size={12} class="shrink-0" />
          <span>Insert into New Split Shell</span>
        </button>
      {/if}
    {/if}
    <div class="gp-menu-sep my-0.5" role="separator"></div>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-find"
      onclick={() => { contextMenu = null; void openFind(); }}
    >
      <Search size={12} class="shrink-0" />
      <span>Find…</span>
      <span class="ml-auto text-micro text-textMuted">{platformChord("⌘F", "Ctrl+Shift+F", $hostPlatform.os)}</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="terminal-ctx-clear"
      onclick={() => closeContextMenu(() => { clearScrollback(); })}
    >
      <X size={12} class="shrink-0" />
      <span>Clear Scrollback</span>
    </button>
    <button
      type="button"
      role="menuitemcheckbox"
      aria-checked={$interfaceStore.terminalCopyOnSelect}
      class="gp-menu-item"
      data-testid="terminal-ctx-copy-on-select"
      onclick={() => {
        interfaceStore.setTerminalCopyOnSelect(!$interfaceStore.terminalCopyOnSelect);
      }}
    >
      <Copy size={12} class="shrink-0" />
      <span>Select-to-Copy</span>
      <span class="ml-auto text-micro text-textMuted">{$interfaceStore.terminalCopyOnSelect ? "On" : "Off"}</span>
    </button>
  </div>
{/if}
