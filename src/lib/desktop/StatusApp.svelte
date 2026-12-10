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
  import { installTransparencyPreference } from "../ui/transparencyPreference";
  let snapshot = $state<MenuState | null>(null);
  let error = $state<string | null>(null);
  let pending = $state(false);
  let host: HTMLDivElement;
  let disposed = false;
  function apply(next: MenuState) {
    snapshot = next;
    error = null;
    document.documentElement.classList.toggle("dark", next.checked.includes("theme-dark"));
    document.documentElement.classList.toggle("light", next.checked.includes("theme-light"));
  }
  const connection = createStatusConnection({
    read: () => invoke<MenuState>("cmd_get_status_state"),
    subscribe: (receive) =>
      listen<MenuState>("gitpulse-status-state", ({ payload }) => receive(payload)),
    apply,
    failed: (cause) => {
      error = formatError(cause);
    },
  });
  async function action(id: string) {
    if (id === "retry") {
      await connection.connect();
      return;
    }
    if (pending && id !== "dismiss") return;
    pending = true;
    error = null;
    try {
      await invoke("cmd_status_action", { id, repoPath: snapshot?.activePath ?? null });
    } catch (cause) {
      if (!disposed) error = formatError(cause);
    } finally {
      pending = false;
    }
  }
  onMount(() => {
    if (!isTauri()) {
      error = "Open this panel from the Waylode menu bar icon.";
      return;
    }
    void connection.connect();
    // WKWebView lacks `prefers-reduced-transparency`; the native bridge stamps
    // `data-transparency` on <html> for StatusPopover to key off.
    const stopTransparency = installTransparencyPreference();
    const stopThemeSync = listen<string>("waylode:theme-changed", ({ payload }) => {
      document.documentElement.classList.toggle("dark", payload === "dark");
      document.documentElement.classList.toggle("light", payload === "light");
    });
    const stopResize = mountStatusResize(host, {
      send: (height) => invoke("cmd_resize_status", { height }),
      failed: (cause) => {
        if (!disposed) error = formatError(cause);
      },
      isDisposed: () => disposed,
    });
    return () => {
      disposed = true;
      connection.dispose();
      void stopTransparency.then((stop) => stop());
      void stopThemeSync.then((unlisten) => unlisten());
      stopResize();
    };
  });
</script>

<div bind:this={host}>
  <StatusPopover
    {snapshot}
    {error}
    {pending}
    material={isTauri() && isMacOS() ? "native" : "opaque"}
    onaction={(id) => void action(id)}
  />
</div>
