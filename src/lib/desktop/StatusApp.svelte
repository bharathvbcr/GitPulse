<script lang="ts">
  import { onMount } from "svelte";
  import { invoke } from "../ipc/invoke";
  import { listen } from "@tauri-apps/api/event";
  import StatusPopover from "./StatusPopover.svelte";
  import type { MenuState } from "./menuState";
  import { createStatusConnection } from "./statusConnection";
  import { mountStatusResize } from "./statusResize";
  import { isMacOS, isTauri } from "../platform";
  import { formatError } from "../ui/formatError";
  import {
    installTransparencyPreference,
    setUserTransparencyReduced,
  } from "../ui/transparencyPreference";
  import { planAppearance, writeAppearance } from "../ui/appearance/apply";
  import { applyAccent, setAccentOverride } from "../ui/accents";
  import { syncBrandLogoStore } from "../ui/appearance/brandLogoStore";
  import {
    appearancePrefsFromSnapshot,
    getAppearanceState,
    listenAppearanceChanged,
    resolveAppearanceTheme,
    type AppearanceSnapshot,
  } from "../ui/appearance/appearanceState";

  let snapshot = $state<MenuState | null>(null);
  let error = $state<string | null>(null);
  let pending = $state(false);
  let host: HTMLDivElement;
  let disposed = false;

  let lastAppearanceSeq = 0;
  let lastAppearanceSnapshot: AppearanceSnapshot | null = null;

  function stampThemeClass(theme: "dark" | "light") {
    document.documentElement.classList.toggle("dark", theme === "dark");
    document.documentElement.classList.toggle("light", theme === "light");
  }

  function applyAppearanceSnapshot(next: AppearanceSnapshot) {
    if (disposed || next.seq < lastAppearanceSeq) return;
    lastAppearanceSeq = next.seq;
    lastAppearanceSnapshot = next;
    const theme = resolveAppearanceTheme(next.themePreference, next.resolvedTheme);
    stampThemeClass(theme);
    const prefs = appearancePrefsFromSnapshot(next);
    const plan = planAppearance(prefs, {
      theme,
      nativeMaterial: isTauri() && isMacOS(),
    });
    setAccentOverride(plan.accentOverride);
    writeAppearance(plan, document.documentElement);
    applyAccent(prefs.accent, theme, document.documentElement);
    setUserTransparencyReduced(next.reduceTransparency);
    syncBrandLogoStore(prefs.logoStyle, prefs.logoPalette);
  }

  function apply(next: MenuState) {
    snapshot = next;
    error = null;
    // Before the first authoritative AppearanceSnapshot arrives, resolve
    // theme-dark / theme-light / theme-system so light desktops still stamp
    // `.light` instead of leaving both theme classes unset.
    if (lastAppearanceSeq === 0) {
      const pref = next.checked.includes("theme-dark")
        ? "dark"
        : next.checked.includes("theme-light")
          ? "light"
          : "system";
      stampThemeClass(resolveAppearanceTheme(pref));
    }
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
    // Subscribe before fetching so no update between subscribe and hydrate is missed.
    const stopAppearanceSync = listenAppearanceChanged((incoming) => {
      applyAppearanceSnapshot(incoming);
    });
    void getAppearanceState()
      .then((initial) => {
        if (initial && initial.seq > 0) applyAppearanceSnapshot(initial);
      })
      .catch(() => {});

    let removeMediaListener: (() => void) | null = null;
    if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
      const media = window.matchMedia("(prefers-color-scheme: dark)");
      const onMediaChange = () => {
        if (lastAppearanceSnapshot && lastAppearanceSnapshot.themePreference === "system") {
          applyAppearanceSnapshot(lastAppearanceSnapshot);
        } else if (lastAppearanceSeq === 0 && snapshot) {
          apply(snapshot);
        }
      };
      if (typeof media.addEventListener === "function") {
        media.addEventListener("change", onMediaChange);
        removeMediaListener = () => media.removeEventListener("change", onMediaChange);
      } else if (typeof media.addListener === "function") {
        media.addListener(onMediaChange);
        removeMediaListener = () => media.removeListener(onMediaChange);
      }
    }

    const stopResize = mountStatusResize(host, {
      send: (height) => invoke("cmd_resize_status", { height }),
      failed: (cause) => { if (!disposed) error = formatError(cause); },
      isDisposed: () => disposed,
    });
    return () => {
      disposed = true;
      connection.dispose();
      removeMediaListener?.();
      void stopTransparency.then((stop) => stop());
      void stopAppearanceSync.then((unlisten) => unlisten());
      stopResize();
    };
  });
</script>
<div bind:this={host}><StatusPopover {snapshot} {error} {pending}
  material={isTauri() && isMacOS() ? "native" : "opaque"} onaction={(id) => void action(id)} /></div>
