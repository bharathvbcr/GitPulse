import "./app.css";
import { mount } from "svelte";
import PopoutShell from "./lib/components/PopoutShell.svelte";
import { applyPlatformClass } from "./lib/platform";
import { loadHostPlatform } from "./lib/stores/platformStore";
import { configureReadCancellation, configureSharedReads } from "./lib/ipc/invoke";
import { cancelRead, CANCELLABLE_READ_COMMANDS, SHARED_READ_COMMANDS } from "./lib/ipc/sharedReads";

applyPlatformClass();
configureSharedReads(SHARED_READ_COMMANDS);
configureReadCancellation(CANCELLABLE_READ_COMMANDS, cancelRead);
void loadHostPlatform();

const root = document.getElementById("popout-root");
if (!root) throw new Error("Popout window root is missing");

const app = mount(PopoutShell, { target: root });

export default app;
