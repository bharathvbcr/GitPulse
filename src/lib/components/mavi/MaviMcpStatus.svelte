<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** How many of a thread's MCP servers are connected, as its agent reported them, and each one's status. */
  import Plug from "@lucide/svelte/icons/plug";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import type { MaviMcpServer } from "../../mavi/types";

  const uid = $props.id();

  let { servers, onOpenPanel }: { servers: readonly MaviMcpServer[]; onOpenPanel?: () => void } = $props();

  let open = $state(false);
  let triggerEl: HTMLButtonElement | undefined = $state();
  let connected = $derived(servers.filter((server) => server.status === "connected").length);

  const dismissal: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, align: "end" },
    inset: 8,
    dismiss: { inside: `[data-mavi-mcp="${uid}"]`, escape: "capture", resize: true },
    dialogKeyboard: true,
    onDismiss: (reason) => {
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });
</script>

{#if servers.length > 0}
  <div class="relative" data-mavi-mcp={uid}>
    <button
      type="button"
      class="gp-btn"
      data-variant="ghost"
      data-size="sm"
      bind:this={triggerEl}
      aria-expanded={open}
      aria-haspopup="dialog"
      title="MCP servers this thread's agent reported"
      data-testid="mavi-mcp-status"
      onclick={() => (open = !open)}
    >
      <Plug size={11} aria-hidden="true" /> MCP {connected}/{servers.length}
    </button>
    {#if open}
      <div
        use:portal={"body"}
        use:popover={dismissal}
        in:popupEnter
        out:popoverExit
        data-mavi-mcp={uid}
        class="fixed gp-menu w-72"
        style:z-index={LAYERS.MENU}
        role="dialog"
        aria-label="MCP servers"
      >
        <!-- Justified: the list scrolls, so the keyboard needs a way to reach it. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <ul class="p-2.5 flex flex-col gap-1 max-h-80 overflow-y-auto" tabindex="0">
          {#each servers as server, i (i)}
            <li class="flex items-center gap-2 text-xs">
              <span class="text-textPrimary truncate min-w-0 flex-1" title={server.name}>{server.name}</span>
              <span class="gp-chip shrink-0" data-tone={server.status === "connected" ? "ok" : server.status === "failed" ? "danger" : "neutral"}>{server.status}</span>
            </li>
          {/each}
        </ul>
        {#if onOpenPanel}
          <div class="px-2.5 pb-2.5">
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              data-testid="mavi-mcp-open-panel"
              onclick={() => {
                open = false;
                onOpenPanel();
              }}
            >
              Open the MCP panel
            </button>
          </div>
        {/if}
      </div>
    {/if}
  </div>
{/if}
