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
    prepareRenderedMarkdownFragment,
    type MarkdownClickContext,
    type MarkdownNote,
  } from "../files/markdownLinks";
  import { decodeBase64ToBlobUrl, readMarkdownMedia } from "../files/markdevRender";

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

  const activeBlobUrls = new Set<string>();
  let renderGeneration = 0;

  function revokeBlobUrl(url: string) {
    activeBlobUrls.delete(url);
    URL.revokeObjectURL(url);
  }

  function revokeAllBlobUrls() {
    for (const url of activeBlobUrls) {
      URL.revokeObjectURL(url);
    }
    activeBlobUrls.clear();
  }

  $effect(() => {
    const el = container;
    const currentHtml = html;
    const currentNote = note;
    // A notice and any local media blob URLs belong to the document they were raised on.
    renderGeneration += 1;
    notice = null;
    revokeAllBlobUrls();
    const cleanup = () => {
      renderGeneration += 1;
      revokeAllBlobUrls();
    };
    if (!el) return cleanup;
    if (!currentHtml) {
      el.replaceChildren();
      return cleanup;
    }
    el.replaceChildren(prepareRenderedMarkdownFragment(currentHtml, currentNote, el.ownerDocument));
    return cleanup;
  });

  async function loadLocalMedia(repoPath: string, filePath: string): Promise<string> {
    const startedGeneration = renderGeneration;
    const media = await readMarkdownMedia(repoPath, filePath);
    const url = decodeBase64ToBlobUrl(media);
    if (startedGeneration !== renderGeneration) {
      URL.revokeObjectURL(url);
      return "";
    }
    activeBlobUrls.add(url);
    return url;
  }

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

  function clickContext(): MarkdownClickContext | null {
    if (!container) return null;
    return {
      container,
      note,
      openExternal,
      openFile,
      copy: copyText,
      report: (message) => (notice = message),
      loadLocalMedia,
      revokeBlobUrl,
    };
  }

  function onActivate(event: MouseEvent) {
    // Middle click would open a link in a new webview window; claim it too.
    if (event.type === "auxclick" && event.button !== 1) return;
    const ctx = clickContext();
    if (!ctx) return;
    notice = null;
    handleMarkdownClick(event, ctx);
  }

  function onKeydown(event: KeyboardEvent) {
    const ctx = clickContext();
    if (!ctx) return;
    handleMarkdownKeydown(event, ctx);
  }

  $effect(() => {
    const el = container;
    if (!el) return;
    el.addEventListener("click", onActivate);
    el.addEventListener("auxclick", onActivate);
    el.addEventListener("keydown", onKeydown);
    return () => {
      el.removeEventListener("click", onActivate);
      el.removeEventListener("auxclick", onActivate);
      el.removeEventListener("keydown", onKeydown);
    };
  });
</script>

{#if notice}
  <div class="gp-md-notice" role="status">
    <span>{notice}</span>
    <button type="button" class="gp-md-notice-dismiss" onclick={() => (notice = null)} aria-label="Dismiss">×</button>
  </div>
{/if}
<div bind:this={container} class="gp-markdown {className}"></div>
