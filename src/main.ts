// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import "./app.css";
import App from "./App.svelte";
import { mount } from "svelte";
import { applyPlatformClass, isTauri } from "./lib/platform";
import { installBrowseRequests } from "./lib/browser/browseRequests";
import { installAgentKickoffRequests, installAgentStartNotices } from "./lib/terminal/launchRequests";
import { installChildSpawnListener } from "./lib/terminal/agentEvents";
import { installNativeRendering } from "./lib/desktop/nativeRendering";
import { installPageDragBridge } from "./lib/desktop/pageDrag";
import { installGlobalDiagnostics, diagnostics } from "./lib/diagnostics/diagnostics";
import { installLogForwarding } from "./lib/diagnostics/forward";
import { installResponsivenessDiagnostics } from "./lib/diagnostics/responsiveness";
import { installNavigationDiagnostics } from "./lib/diagnostics/navigation";
import { get } from "svelte/store";
import { interfaceStore } from "./lib/stores/interfaceStore";
import { hostPlatformNow } from "./lib/stores/platformStore";
import { LAYERS } from "./lib/ui/layers";
import { repoStore } from "./lib/stores/repoStore";
import { configureReadCancellation, configureSharedReads, configureTransportInvoke } from "./lib/ipc/invoke";
import { createTransportInvoke } from "./lib/ipc/gpuiBridge";
import { cancelRead, CANCELLABLE_READ_COMMANDS, SHARED_READ_COMMANDS } from "./lib/ipc/sharedReads";
import { registerBootListenersPromise } from "./lib/runtime/bootListeners";
import { parseStage1BenchParams } from "./lib/terminal/stage1Bench";
import { parsePopoutQuery } from "./lib/windowing/popout";

// A detached diff or terminal window loads this same entry point.
const isPopoutMode = parsePopoutQuery(window.location.search) !== null;

applyPlatformClass();

// Identical in-flight snapshot reads are joined in this window only; the
// status popover's bundle never carries the list (see `configureSharedReads`).
configureSharedReads(SHARED_READ_COMMANDS);
// Likewise the reads the backend can stop once their last caller has gone.
configureReadCancellation(CANCELLABLE_READ_COMMANDS, cancelRead);
// Route bridged commands to the Stage 2 GPUI shell when present; injected here
// so the status popover's import closure never pulls in `gpuiBridge.ts`.
configureTransportInvoke(createTransportInvoke);

// Host platform profile is seeded by `BootCoordinator` from `cmd_boot_snapshot`
// (falling back to `loadHostPlatform()` only if the snapshot section fails).

// The two opt-in macOS rendering switches (Liquid Glass, 120 Hz). Both are off
// by default, and with both off nothing is sent: the window already has its
// standard material and WebKit its default pacing. Once a switch is on, its
// stored value is sent after the host profile arrives, and any refusal is
// written to Diagnostics with its reason.
if (isTauri()) {
  const stopNativeRendering = installNativeRendering();
  import.meta.hot?.dispose(stopNativeRendering);
}

// Drags inside the page (a file onto the dock, a tab along its strip). The
// window's own file-drop handler takes them on macOS and Windows; on Linux
// WebKitGTK gives them to the page, and the bridge stays out of the way.
if (isTauri()) {
  const stopPageDrags = installPageDragBridge(window, {
    enabled: () => hostPlatformNow().os !== "linux",
    ghostZIndex: LAYERS.TOOLTIP,
  });
  import.meta.hot?.dispose(stopPageDrags);
}

// Capture every failure channel (uncaught errors, unhandled rejections,
// console.error/warn) into the diagnostics ring buffer; the originals still
// reach devtools with the same prefixes as before. Retrieve via the
// Diagnostics panel (header bug icon or the command palette).
installGlobalDiagnostics(diagnostics);
// Warnings and errors also go to the durable log on disk, which keeps seven
// days; inert outside the Tauri runtime (browser harness pages, unit tests).
const stopLogForwarding = installLogForwarding(diagnostics);
import.meta.hot?.dispose(stopLogForwarding);
// One info line per terminal resize, renderer swap and context loss, so a flicker
// can be matched to its cause in the same log. Loaded apart from the main chunk:
// the ring itself lives with the (lazy) terminal code, which records into it
// whether or not this forwarder has attached yet.
const stopResizeLogForwarding = import("./lib/terminal/resizeLogDiagnostics")
  .then(({ installResizeLogForwarding }) => installResizeLogForwarding())
  .catch((error: unknown) => {
    console.warn("[terminal] resize lines are not reaching the app log:", error);
    return null;
  });
import.meta.hot?.dispose(() => {
  void stopResizeLogForwarding.then((stop) => stop?.());
});
// Late samples name the visible surface; a repository view also names its tab.
const stopResponsivenessDiagnostics = installResponsivenessDiagnostics(diagnostics, {
  view: () => {
    const surface = get(interfaceStore).globalSurface;
    return surface === "repository" ? `repository/${get(repoStore).activeTab}` : surface;
  },
});
import.meta.hot?.dispose(stopResponsivenessDiagnostics);
// Times each switch of surface, repository or view; the startup destination
// is the launch, not a navigation.
const navigation = installNavigationDiagnostics(diagnostics);
let destination: string | null = null;
let surface = get(interfaceStore).globalSurface;
let repo = get(repoStore);
const followDestination = () => {
  const key = surface === "repository" ? `repository\n${repo.currentPath ?? ""}\n${repo.activeTab}` : surface;
  if (key === destination) return;
  const first = destination === null;
  destination = key;
  if (!first) navigation.navigate(key, surface === "repository" ? `repository/${repo.activeTab}` : surface);
};
const stopNavigationSurface = interfaceStore.subscribe((state) => { surface = state.globalSurface; followDestination(); });
const stopNavigationRepo = repoStore.subscribe((state) => { repo = state; followDestination(); });
import.meta.hot?.dispose(() => {
  stopNavigationSurface();
  stopNavigationRepo();
  navigation.stop();
});

const stage1Bench = parseStage1BenchParams(window.location.search);

const app = stage1Bench
  ? (() => {
      void import("./lib/components/Stage1BenchPane.svelte").then(({ default: Stage1BenchPane }) => {
        mount(Stage1BenchPane, {
          target: document.getElementById("app")!,
          props: {
            sessionId: stage1Bench.sessionId,
            engine: stage1Bench.engine,
          },
        });
      });
      return null;
    })()
  : mount(App, {
      target: document.getElementById("app")!,
    });

// Browser sessions an agent asks for (`gitpulse_browser_open`), heard from the
// start so a request does not wait for a dock to be opened first. Main window
// only: these requests are broadcast, and a popout that also heard them would
// open the browser session or spawn the agent a second time.
if (isTauri() && !stage1Bench && !isPopoutMode) {
  const stopBrowseRequests = installBrowseRequests().catch((error: unknown) => {
    console.warn("[browser] agent browser session requests are not being heard:", error);
    return null;
  });
  const stopKickoffRequests = installAgentKickoffRequests().catch((error: unknown) => {
    console.warn("[terminal] agent kickoff session requests are not being heard:", error);
    return null;
  });
  const stopChildSpawnListener = installChildSpawnListener().catch((error: unknown) => {
    console.warn("[terminal] child spawn boot listener is not active:", error);
    return null;
  });
  const stopStartNotices = installAgentStartNotices().catch((error: unknown) => {
    console.warn("[terminal] notices about what agents start are not being heard:", error);
    return null;
  });
  registerBootListenersPromise(
    Promise.all([stopBrowseRequests, stopKickoffRequests, stopChildSpawnListener, stopStartNotices]),
  );
  import.meta.hot?.dispose(() => {
    void stopBrowseRequests.then((stop) => stop?.());
    void stopKickoffRequests.then((stop) => stop?.());
    void stopChildSpawnListener.then((stop) => stop?.());
    void stopStartNotices.then((stop) => stop?.());
  });
}

export default app;
