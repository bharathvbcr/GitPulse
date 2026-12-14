<script lang="ts">
  import { onMount } from "svelte";
  import { writable } from "svelte/store";
  import { invoke } from "../ipc/invoke";
  import { listen } from "@tauri-apps/api/event";
  import StatusPopover from "./StatusPopover.svelte";
  import type { MenuState } from "./menuState";
  import { createStatusConnection } from "./statusConnection";
  import { mountStatusResize } from "./statusResize";
  import {
    subscribeAppearance,
    type AppearanceSnapshot,
  } from "./appearanceSync";
  import { isMacOS, isTauri } from "../platform";
  import { formatError } from "../ui/formatError";
  import { installTransparencyPreference } from "../ui/transparencyPreference";
  import {
    APPEARANCE_DEFAULTS,
    installAppearance,
    sanitizeAppearance,
    type AppearancePrefs,
  } from "../ui/appearance/apply";
  import type { Appearance } from "../ui/color/derive";
  let snapshot = $state<MenuState | null>(null);
  let error = $state<string | null>(null);
  let pending = $state(false);
  let host: HTMLDivElement;
  let disposed = false;
  const resolvedTheme = writable<Appearance>("dark");
  const appearancePrefs = writable<AppearancePrefs>(APPEARANCE_DEFAULTS);
  const statusPlatform = writable({ native_material: false, in_app_backdrop: false });
  function applyResolvedPolarity(theme: Appearance) {
    resolvedTheme.set(theme);
    document.documentElement.classList.toggle("dark", theme === "dark");
    document.documentElement.classList.toggle("light", theme === "light");
  }
  function applyAppearanceSnapshot(next: AppearanceSnapshot) {
    const theme: Appearance = next.resolvedTheme === "light" ? "light" : "dark";
    applyResolvedPolarity(theme);
    if (next.appearanceJson) {
      try {
        const parsed = JSON.parse(next.appearanceJson) as Record<string, unknown>;
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
          appearancePrefs.set(sanitizeAppearance(parsed));
        }
      } catch {
        /* ignore malformed appearance payload */
      }
    }
  }
  function apply(next: MenuState) {
    snapshot = next; error = null;
    if (next.checked.includes("theme-dark")) applyResolvedPolarity("dark");
    else if (next.checked.includes("theme-light")) applyResolvedPolarity("light");
  }
  const connection = createStatusConnection({
    read: () => invoke<MenuState>("cmd_get_status_state"),
    subscribe: (receive) => listen<MenuState>("gitpulse-status-state", ({ payload }) => receive(payload)),
    apply,
    failed: (cause) => { error = formatError(cause); },
  });
  async function action(id: string) {
    if (id === "retry") { await connection.connect(); return; }
    if (pending && id !== "dismiss") return;
    pending = true; error = null;
    try { await invoke("cmd_status_action", { id, repoPath: snapshot?.activePath ?? null }); }
    catch (cause) { if (!disposed) error = formatError(cause); }
    finally { pending = false; }
  }
  onMount(() => {
    if (!isTauri()) { error = "Open this panel from the Waylode menu bar icon."; return; }
    void connection.connect();
    // WKWebView lacks `prefers-reduced-transparency`; the native bridge stamps
    // `data-transparency` on <html> for StatusPopover to key off.
    const stopTransparency = installTransparencyPreference();
    const stopAppearanceTokens = installAppearance({
      prefs: appearancePrefs,
      theme: resolvedTheme,
      platform: statusPlatform,
    });
    const stopAppearanceSync = subscribeAppearance(applyAppearanceSnapshot);
    const stopResize = mountStatusResize(host, {
      send: (height) => invoke("cmd_resize_status", { height }),
      failed: (cause) => { if (!disposed) error = formatError(cause); },
      isDisposed: () => disposed,
    });
    return () => {
      disposed = true;
      connection.dispose();
      void stopTransparency.then((stop) => stop());
      stopAppearanceSync();
      stopAppearanceTokens();
      stopResize();
    };
  });
</script>
<div bind:this={host}><StatusPopover {snapshot} {error} {pending}
  material={isTauri() && isMacOS() ? "native" : "opaque"} onaction={(id) => void action(id)} /></div>
