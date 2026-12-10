<script lang="ts">
  /**
   * Reusable Svelte 5 Shadow DOM boundary for agent supervision controls.
   *
   * Attaches an open ShadowRoot on mount, moves the rendered supervision
   * subtree into it, and adopts only Waylode's compiled app stylesheets
   * (excluding `#waylode-mod-styles`) plus an explicit `:host` reset for
   * every inheritable property a mod can set. Document-level mod CSS can
   * therefore never match or style controls inside this wrapper.
   *
   * Under SSR (`svelte/server`), children render directly inside the host so
   * server-render contract and accessibility tests continue to inspect markup.
   */
  import { onMount, type Snippet } from "svelte";
  import { registerShadowHost } from "../ui/shadowStyles";

  let {
    children,
    display = "block",
    class: className = "",
  }: {
    children: Snippet;
    display?: "block" | "inline-flex" | "inline-block" | "contents";
    class?: string;
  } = $props();

  let hostEl: HTMLDivElement | undefined = $state();
  let contentEl: HTMLDivElement | undefined = $state();

  onMount(() => {
    if (!hostEl || !contentEl || typeof hostEl.attachShadow !== "function") return;
    const shadowRoot = hostEl.shadowRoot ?? hostEl.attachShadow({ mode: "open" });
    if (contentEl.parentNode !== shadowRoot) {
      shadowRoot.appendChild(contentEl);
    }
    const unregister = registerShadowHost(shadowRoot, contentEl);
    return () => {
      unregister();
      contentEl?.remove();
    };
  });
</script>

<div
  bind:this={hostEl}
  data-waylode-shadow-host="true"
  data-waylode-protected="true"
  class={className || undefined}
  style:display={display}
>
  <div bind:this={contentEl} class="contents" data-shadow-content>
    {@render children()}
  </div>
</div>
