// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import { listen } from "@tauri-apps/api/event";
import { get } from "svelte/store";
import { isTauri } from "../platform";
import { pageZoom } from "../ui/uiScale";
import { droppedPaths, reduceFileDrop } from "./fileDrop";
import { hostPlatform } from "../stores/platformStore";
import { resolvePathTarget } from "../files/explorerFolder";
import {
  dispatchNativeMenu,
  type NativeMenuHandlers,
  type NativeEvent,
} from "./nativeActions";
import { createListenerTracker } from "../dom/listenerTracker";

export async function takePendingOpen(): Promise<string | null> {
  if (!isTauri()) return null;
  try {
    return await invoke<string | null>("cmd_take_pending_open");
  } catch {
    return null;
  }
}

export async function syncRecentMenu(paths: string[]): Promise<void> {
  if (!isTauri()) return;
  await invoke("cmd_set_recent_menu", { paths });
}

export async function resolveGitRoot(path: string): Promise<string> {
  return invoke<string>("cmd_resolve_git_root", { path });
}

interface DraggedPaths {
  paths: string[];
  /** Every path is known to be a file. A folder is typed into a session, never opened in a pane. */
  filesOnly: boolean;
}

/** Longest a drop waits to hear what was dropped: a stalled network volume must not swallow it. */
const RESOLVE_WAIT_MS = 1500;
/** Paths asked about in one drag; past this it is no single file a pane could open. */
const RESOLVE_MAX = 20;

/**
 * Asks what the dragged paths are, and for the name the repository knows them
 * by: `/tmp/a` dragged from Finder is `/private/tmp/a` to Git. A path whose own
 * last part is the link keeps the name the person dragged.
 */
async function describePaths(paths: string[]): Promise<DraggedPaths> {
  const unknown = { paths, filesOnly: false };
  if (paths.length === 0 || paths.length > RESOLVE_MAX) return unknown;
  const lastPart = (path: string) => path.split(/[\\/]/).filter(Boolean).pop();
  try {
    const targets = await Promise.all(paths.map((path) => resolvePathTarget(path)));
    return {
      paths: targets.map((target, index) =>
        target?.exists && !target.canonicalPath.startsWith("\\\\?\\") && lastPart(target.canonicalPath) === lastPart(paths[index])
          ? target.canonicalPath
          : paths[index],
      ),
      filesOnly: targets.every((target) => target?.targetKind === "file"),
    };
  } catch {
    return unknown;
  }
}

export async function subscribeNativeShell(handlers: NativeMenuHandlers): Promise<() => void> {
  if (!isTauri()) return () => {};

  // Handles are collected as they resolve so a later failure unwinds the
  // earlier listeners (and any sibling that resolves after dispose) instead of
  // leaking them.
  const listeners = createListenerTracker();
  const trackAsync = async (register: Promise<() => void>): Promise<void> => {
    listeners.track(await register);
  };
  try {
    let scaleFactor = 1;
    // In-app HTML5/pointer drags also emit native enter/over, but without file
    // paths. reduceFileDrop is what keeps the drop veil off the Kanban board
    // and the tab strip.
    let sawFiles = false;
    let overlay = false;
    /** The page has been told about the files over the window (`setNativeDrag`). */
    let announced = false;
    let dragged: DraggedPaths = { paths: [], filesOnly: false };
    let describing: Promise<DraggedPaths> = Promise.resolve(dragged);
    /** Counts drags, so an answer about one is never applied to the next. */
    let gesture = 0;

    const setOverlay = (next: boolean) => {
      // `over` during a file drag must re-assert true so App's hide-grace
      // timer from a spurious leave is cancelled. False→false is skipped so
      // Kanban card drags do not start that timer on every pointer move.
      if (next || next !== overlay) handlers.setDropActive?.(next);
      overlay = next;
    };

    const windowSetup = (async () => {
      // Dynamic import mirrors windowChrome.ts: a static import here would pin
      // @tauri-apps/api/window and terminal drop-zone helpers into the startup
      // entry chunk under Vite.
      const [{ getCurrentWindow }, { nativeDropToCssPoint, terminalDropZones }] = await Promise.all([
        import("@tauri-apps/api/window"),
        import("../terminal/dropZoneRegistry"),
      ]);
      const appWindow = getCurrentWindow();
      const readScaleFactor = async (): Promise<number> => {
        if (typeof appWindow.scaleFactor !== "function") return 1;
        try {
          const sf = await appWindow.scaleFactor();
          return Number.isFinite(sf) && sf > 0 ? sf : 1;
        } catch {
          return 1;
        }
      };

      const [initialScaleFactor] = await Promise.all([
        readScaleFactor(),
        trackAsync(
          appWindow.onDragDropEvent(async ({ payload }) => {
            const decision = reduceFileDrop(payload, { sawFiles });
            sawFiles = decision.sawFiles;
            const point =
              "position" in payload && payload.position
                ? nativeDropToCssPoint(payload.position, {
                    os: get(hostPlatform).os,
                    scaleFactor,
                    zoom: get(pageZoom),
                  })
                : null;
            const announce = (paths: string[] | null) => {
              if (announced === (paths !== null)) return;
              announced = paths !== null;
              terminalDropZones.setNativeDrag(paths);
            };

            if (payload.type === "enter") {
              void readScaleFactor().then((sf) => {
                scaleFactor = sf;
              });
              const mine = ++gesture;
              dragged = { paths: droppedPaths(payload.paths), filesOnly: false };
              describing = describePaths(dragged.paths);
              void describing.then((described) => {
                if (mine === gesture) dragged = described;
              });
            }

            if (payload.type === "leave" || !sawFiles) {
              if (decision.dropped === null) {
                if (announced) terminalDropZones.clearHover();
                announce(null);
                setOverlay(false);
                return;
              }
            }

            if (decision.dropped !== null) {
              setOverlay(false);
              const dropped = droppedPaths(payload.type === "drop" ? payload.paths : []);
              // Aimed now: while the files are looked up a held dock could still open and move everything.
              const blocked = point !== null && terminalDropZones.blockedAt(point);
              const deliver = point !== null && !blocked ? terminalDropZones.aimAtCssPoint(point) : null;
              terminalDropZones.clearHover();
              // A drop with no `enter` before it was never described.
              const answer = dragged.paths.length > 0 ? describing : describePaths(dropped);
              // Another drag can enter while this one waits, so its state is let go first.
              const mine = ++gesture;
              dragged = { paths: [], filesOnly: false };
              const described = await Promise.race([
                answer,
                new Promise<DraggedPaths>((resolve) =>
                  setTimeout(() => resolve({ paths: dropped, filesOnly: false }), RESOLVE_WAIT_MS),
                ),
              ]);
              const taken = blocked || Boolean(deliver?.(described.paths, described.filesOnly));
              // After the drop: a surface shown only during a drag must still be there to take it.
              if (mine === gesture) announce(null);
              if (!taken) handlers.openDropped(described.paths);
              return;
            }

            announce(dragged.paths);
            // Behind a dialog nothing takes a drop, so nothing offers to.
            if (point && terminalDropZones.blockedAt(point)) {
              terminalDropZones.clearHover();
              setOverlay(false);
              return;
            }
            const zone = point && terminalDropZones.hoverCssPoint(point, dragged.paths, dragged.filesOnly);
            setOverlay(decision.overlay && !zone);
          }),
        ),
      ]);
      scaleFactor = initialScaleFactor;
    })();

    const settled = await Promise.allSettled([
      trackAsync(
        listen<NativeEvent>("gitpulse-menu", (event) => {
          dispatchNativeMenu(event.payload, handlers);
        }),
      ),
      trackAsync(
        listen<NativeEvent>("gitpulse-open-repo", (event) => {
          if (event.payload.path) handlers.openRepo(event.payload.path);
        }),
      ),
      trackAsync(
        listen<string>("gitpulse-open-error", (event) => {
          handlers.openError(event.payload);
        }),
      ),
      windowSetup,
    ]);
    const rejected = settled.find(
      (result): result is PromiseRejectedResult => result.status === "rejected",
    );
    if (rejected) {
      throw rejected.reason;
    }
  } catch (err) {
    listeners.dispose();
    throw err;
  }

  return () => listeners.dispose();
}
