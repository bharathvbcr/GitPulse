import "./app.css";
import { mount } from "svelte";
import PopoutShell from "./lib/components/PopoutShell.svelte";
import { applyPlatformClass } from "./lib/platform";
import { configureReadCancellation, configureSharedReads } from "./lib/ipc/invoke";
import { cancelRead, CANCELLABLE_READ_COMMANDS, SHARED_READ_COMMANDS } from "./lib/ipc/sharedReads";
import { installGlobalDiagnostics, diagnostics } from "./lib/diagnostics/diagnostics";
import { installLogForwarding } from "./lib/diagnostics/forward";
import { installDisplayPreferences } from "./lib/ui/displayPreferences";

applyPlatformClass();

configureSharedReads(SHARED_READ_COMMANDS);
configureReadCancellation(CANCELLABLE_READ_COMMANDS, cancelRead);

installGlobalDiagnostics(diagnostics);
const stopLogForwarding = installLogForwarding(diagnostics);
const stopDisplayPreferences = installDisplayPreferences();

import.meta.hot?.dispose(() => {
  stopLogForwarding();
  stopDisplayPreferences();
});

const root = document.getElementById("popout-root");
if (!root) throw new Error("Popout window root is missing");

const app = mount(PopoutShell, { target: root });

export default app;
