import "./app.css";
import App from "./App.svelte";
import { mount } from "svelte";
import { applyPlatformClass, isTauri } from "./lib/platform";
import { installBrowseRequests } from "./lib/browser/browseRequests";
import { installAgentKickoffRequests } from "./lib/terminal/launchRequests";
import { installChildSpawnListener } from "./lib/terminal/agentEvents";
import { loadHostPlatform } from "./lib/stores/platformStore";
import { installNativeRendering } from "./lib/desktop/nativeRendering";
import { installGlobalDiagnostics, diagnostics } from "./lib/diagnostics/diagnostics";
import { installLogForwarding } from "./lib/diagnostics/forward";
import { installResponsivenessDiagnostics } from "./lib/diagnostics/responsiveness";
import { installNavigationDiagnostics } from "./lib/diagnostics/navigation";
import { get } from "svelte/store";
import { interfaceStore } from "./lib/stores/interfaceStore";
import { repoStore } from "./lib/stores/repoStore";
import { configureReadCancellation, configureSharedReads } from "./lib/ipc/invoke";
import { cancelRead, CANCELLABLE_READ_COMMANDS, SHARED_READ_COMMANDS } from "./lib/ipc/sharedReads";
import { registerBootListenersPromise } from "./lib/runtime/idleShedderWiring";
import { parsePopoutQuery } from "./lib/windowing/popout";

const popoutTarget = parsePopoutQuery(window.location.search);
const isPopoutMode = popoutTarget !== null;

applyPlatformClass();

// Identical in-flight snapshot reads are joined in this window only; the
// status popover's bundle never carries the list (see `configureSharedReads`).
configureSharedReads(SHARED_READ_COMMANDS);
// Likewise the reads the backend can stop once their last caller has gone.
configureReadCancellation(CANCELLABLE_READ_COMMANDS, cancelRead);

// Ask the backend which host this is before anything platform-gated renders.
// Fire-and-forget on purpose: the store starts at a conservative fallback that
// claims no native capability, so a slow or failed answer hides a
// platform-exclusive control rather than offering one that cannot work. Kicking
// it off here rather than on first subscribe keeps a gated control from popping
// into the settings page a moment after it opens.
void loadHostPlatform();

// The two opt-in macOS rendering switches (Liquid Glass, 120 Hz). Both are off
// by default, and with both off nothing is sent: the window already has its
// standard material and WebKit its default pacing. Once a switch is on, its
// stored value is sent after the host profile arrives, and any refusal is
// written to Diagnostics with its reason.
if (isTauri()) {
  const stopNativeRendering = installNativeRendering();
  import.meta.hot?.dispose(stopNativeRendering);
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
    if (popoutTarget) return `popout/${popoutTarget.kind}`;
    const surface = get(interfaceStore).globalSurface;
    return surface === "repository" ? `repository/${get(repoStore).activeTab}` : surface;
  },
});
import.meta.hot?.dispose(stopResponsivenessDiagnostics);
// Times each switch of surface, repository or view; the startup destination
// is the launch, not a navigation. Detached popouts do not host main surfaces.
if (!isPopoutMode) {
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
}

const app = mount(App, {
  target: document.getElementById("app")!,
});

// Browser sessions an agent asks for (`gitpulse_browser_open`), heard from the
// start so a request does not wait for a dock to be opened first. Main window
// only: detached popouts do not host the browser dock or agent spawn lifecycle.
if (isTauri() && !isPopoutMode) {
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
  registerBootListenersPromise(Promise.all([stopBrowseRequests, stopKickoffRequests, stopChildSpawnListener]));
  import.meta.hot?.dispose(() => {
    void stopBrowseRequests.then((stop) => stop?.());
    void stopKickoffRequests.then((stop) => stop?.());
    void stopChildSpawnListener.then((stop) => stop?.());
  });
}

export default app;
