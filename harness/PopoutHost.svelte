<script lang="ts">
  import { onMount } from "svelte";
  import PopoutShell from "../src/lib/components/PopoutShell.svelte";
  import { themeStore } from "../src/lib/stores/themeStore";

  interface Props {
    interactive?: boolean;
    onReady?: (api: { setRoute: (search: string) => void; getRoute: () => string }) => void;
  }

  let { interactive = false, onReady }: Props = $props();
  let routeKey = $state(0);
  let currentSearch = $state(typeof window !== "undefined" ? window.location.search : "");

  function setRoute(search: string): void {
    const normalized = search ? (search.startsWith("?") ? search : `?${search}`) : "";
    const nextUrl = `${window.location.pathname}${normalized}`;
    window.history.replaceState(null, "", nextUrl);
    currentSearch = normalized;
    routeKey += 1;
  }

  onMount(() => {
    onReady?.({
      setRoute,
      getRoute: () => currentSearch,
    });
  });
</script>

<div class="h-screen w-screen flex flex-col bg-background text-textPrimary overflow-hidden" data-testid="popout-host">
  {#if interactive}
    <div class="h-8 shrink-0 px-3 flex items-center gap-2 border-b border-border bg-surface text-xs">
      <span class="font-medium text-textMuted">Popout harness:</span>
      <button type="button" class="gp-btn" onclick={() => setRoute("?popout=diff&repo=/workspace/alpha")}>
        Diff route
      </button>
      <button type="button" class="gp-btn" onclick={() => setRoute("?popout=terminal&repo=/workspace/alpha")}>
        Terminal route
      </button>
      <button type="button" class="gp-btn" onclick={() => setRoute("?popout=invalid")}>
        Invalid route
      </button>
      <button type="button" class="gp-btn" onclick={() => themeStore.toggle()}>
        Toggle theme
      </button>
    </div>
  {/if}
  <div class="flex-1 min-h-0 flex flex-col" data-testid="popout-stage">
    {#key routeKey}
      <PopoutShell />
    {/key}
  </div>
</div>
