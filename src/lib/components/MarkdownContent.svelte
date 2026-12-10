<script lang="ts">
  /**
   * Rendered Markdown in the app's document — the one place that inserts it.
   *
   * The HTML is already sanitized by MarkDev's renderer; what this owns is
   * GitPulse's side of the boundary: ids are namespaced before insertion, and
   * every link is judged on click (`markdownLinks.ts`) so the webview never
   * follows one. A link GitPulse will not open says why, inline.
   */
  import { get } from "svelte/store";
  import { openExternal } from "../desktop/openExternal";
  import { copyText } from "../desktop/clipboard";
  import { repoStore } from "../stores/repoStore";
  import { openFileAtAnchor } from "../files/pendingAnchor";
  import {
    findFragmentTarget,
    handleMarkdownClick,
    handleMarkdownKeydown,
    prepareRenderedMarkdown,
    type MarkdownNote,
  } from "../files/markdownLinks";
  import { renderMermaidDiagram } from "../files/mermaidRender";

  let mermaidSeq = 0;

  let {
    html,
    note = null,
    class: className = "",
  }: {
    html: string;
    /** Where the note lives; `null` for text that is not a file. */
    note?: MarkdownNote | null;
    class?: string;
  } = $props();

  let container: HTMLDivElement | undefined = $state();
  let notice = $state<string | null>(null);
  const prepared = $derived(prepareRenderedMarkdown(html, note));

  $effect(() => {
    // A notice describes the document it was raised on.
    void prepared;
    notice = null;
  });

  function openFile(path: string, fragment: string | null) {
    if (!note || !container) return;
    if (path === note.path) {
      const target = fragment ? findFragmentTarget(container, fragment) : null;
      if (fragment && !target) notice = `This document has no section "${fragment}".`;
      (target ?? container).scrollIntoView({ behavior: "smooth", block: "start" });
      return;
    }
    // `selectFilePath` acts on the active repository tab; a note from another
    // checkout must not open a same-named file in this one.
    const state = get(repoStore);
    const activePath = state.openTabs.find((tab) => tab.id === state.activeTabId)?.path ?? "";
    if (activePath !== note.repoPath) {
      notice = "Switch to this note's repository to open its files.";
      return;
    }
    openFileAtAnchor((target) => repoStore.selectFilePath(target), note.repoPath, path, fragment);
    repoStore.setActiveTab("code");
  }

  function onActivate(event: MouseEvent) {
    // Middle click would open a link in a new webview window; claim it too.
    if (event.type === "auxclick" && event.button !== 1) return;
    if (!container) return;
    notice = null;
    handleMarkdownClick(event, {
      container,
      note,
      openExternal,
      openFile,
      copy: copyText,
      report: (message) => (notice = message),
    });
  }

  $effect(() => {
    const el = container;
    if (!el) return;
    el.addEventListener("click", onActivate);
    el.addEventListener("auxclick", onActivate);
    el.addEventListener("keydown", handleMarkdownKeydown);
    return () => {
      el.removeEventListener("click", onActivate);
      el.removeEventListener("auxclick", onActivate);
      el.removeEventListener("keydown", handleMarkdownKeydown);
    };
  });

  $effect(() => {
    const el = container;
    void prepared;
    if (!el) return;
    const frames = Array.from(el.querySelectorAll<HTMLElement>(".gp-md-mermaid"));
    if (frames.length === 0) return;

    let cancelled = false;
    const theme = document.documentElement.classList.contains("light") ? "light" : "dark";

    void (async () => {
      for (const frame of frames) {
        if (cancelled) return;
        const source = frame.querySelector("pre code")?.textContent ?? "";
        const canvas = frame.querySelector<HTMLElement>(".gp-md-mermaid-canvas");
        const sourceWrap = frame.querySelector<HTMLElement>(".gp-md-mermaid-source");
        const errorBanner = frame.querySelector<HTMLElement>(".gp-md-mermaid-error");
        if (!canvas || !sourceWrap || !errorBanner) continue;

        const id = `gp-mermaid-${++mermaidSeq}`;
        const result = await renderMermaidDiagram(source, id, { theme });
        if (cancelled || !frame.isConnected) return;

        if (result.ok) {
          frame.setAttribute("data-mermaid-state", "rendered");
          errorBanner.setAttribute("hidden", "");
          errorBanner.textContent = "";
          canvas.innerHTML = result.svg;
          const isSourceMode = frame.getAttribute("data-mermaid-mode") === "source";
          if (isSourceMode) {
            canvas.setAttribute("hidden", "");
            sourceWrap.removeAttribute("hidden");
          } else {
            canvas.removeAttribute("hidden");
            sourceWrap.setAttribute("hidden", "");
          }
        } else {
          frame.setAttribute("data-mermaid-state", "error");
          frame.setAttribute("data-mermaid-mode", "source");
          errorBanner.textContent = result.error;
          errorBanner.removeAttribute("hidden");
          canvas.innerHTML = "";
          canvas.setAttribute("hidden", "");
          sourceWrap.removeAttribute("hidden");
          for (const tab of frame.querySelectorAll<HTMLElement>(".gp-md-mermaid-tab")) {
            tab.setAttribute("aria-pressed", tab.getAttribute("data-mermaid-view") === "source" ? "true" : "false");
          }
        }
      }
    })();

    return () => {
      cancelled = true;
    };
  });
</script>

{#if notice}
  <div class="gp-md-notice" role="status">
    <span>{notice}</span>
    <button type="button" class="gp-md-notice-dismiss" onclick={() => (notice = null)} aria-label="Dismiss">×</button>
  </div>
{/if}
<div bind:this={container} class="gp-markdown {className}">{@html prepared}</div>
