import { mount } from "svelte";
import { derived } from "svelte/store";
import StatusApp from "./lib/desktop/StatusApp.svelte";
import { isMacOS, isTauri } from "./lib/platform";
import { interfaceStore } from "./lib/stores/interfaceStore";
import { hostPlatform } from "./lib/stores/platformStore";
import { themeStore } from "./lib/stores/themeStore";
import { installAppearance } from "./lib/ui/appearance/apply";
// The popover wears the shared gp-btn / gp-chip / gp-icon-btn utilities and the
// --c-pop-* tokens, both of which are defined in app.css. status.css comes
// second and is unlayered, so its transparent html/body wins over app.css's
// layered body background.
import "./app.css";
import "./status.css";

// Keep `cmd_host_platform` uncalled in this least-privilege window; infer
// native material from the webview platform so in-app `reduceTransparency`
// still stamps `data-transparency="reduced"` on macOS.
const statusPlatform = derived(hostPlatform, (profile) => ({
  ...profile,
  native_material: profile.native_material || (isTauri() && isMacOS()),
}));

const stopAppearance = installAppearance({
  prefs: interfaceStore,
  theme: themeStore,
  platform: statusPlatform,
});
import.meta.hot?.dispose(stopAppearance);

const root = document.getElementById("status-root");
if (!root) throw new Error("Status window root is missing");
mount(StatusApp, { target: root });
