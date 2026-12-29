<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * One file of an ssh thread's folder, read only: what it holds on the host
   * now, and how it differs from HEAD there. The host reads both, bounded and
   * with secrets redacted, and refuses while reading remote files is off. It reads
   * for a session it knows, so a thread without one has to be resumed first.
   */
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import { parsePatch } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import type { RemoteFileTarget } from "../../mavi/composerTriggers";
  import type { MaviHunk, MaviRemoteFilePreview } from "../../mavi/types";
  import Dialog from "../Dialog.svelte";
  import MaviHunks from "./MaviHunks.svelte";

  type Read<T> = { state: "reading" } | { state: "done"; value: T } | { state: "failed"; why: string };
  type Diff = { hunks: MaviHunk[]; binary: boolean; truncated: boolean };

  let {
    target,
    path,
    sessionId = null,
    onclose,
  }: {
    target: RemoteFileTarget;
    path: string;
    /** The thread's session, which the host reads for; null when it has none now. */
    sessionId?: string | null;
    onclose: () => void;
  } = $props();

  let open = $state(true);
  let tab = $state<"file" | "diff">("file");
  let file = $state<Read<MaviRemoteFilePreview>>({ state: "reading" });
  let diff = $state<Read<Diff> | null>(null);

  /** Follows `reading` until the next one starts; a late answer is dropped. */
  function follow<T>(reading: Promise<T>, show: (read: Read<T>) => void): () => void {
    let current = true;
    show({ state: "reading" });
    reading.then(
      (value) => current && show({ state: "done", value }),
      (e: unknown) => current && show({ state: "failed", why: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      current = false;
    };
  }

  $effect(() => {
    if (!sessionId) return;
    return follow(maviClient.readRemoteFile(sessionId, path), (read) => (file = read));
  });

  $effect(() => {
    if (tab !== "diff" || !sessionId) return;
    const reading = maviClient
      .fileDiff(sessionId, path)
      .then((read): Diff => ({ ...parsePatch(read.patch), truncated: read.truncated }));
    return follow(reading, (read) => (diff = read));
  });
</script>

{#snippet waiting(what: string)}
  <p class="flex items-center gap-2 text-meta text-textMuted" role="status">
    <LoaderCircle size={13} class="animate-spin" aria-hidden="true" />
    <span>Reading the {what} from {target.host}…</span>
  </p>
{/snippet}

<Dialog bind:open size="lg" title="File on {target.host}" {onclose}>
  <div class="flex flex-col gap-3" data-testid="mavi-remote-preview">
    <div class="flex items-center gap-2 min-w-0">
      <span class="min-w-0 flex-1 truncate font-mono text-meta text-textPrimary" title={path}>{path}</span>
      {#if file.state === "done"}
        <span class="shrink-0 text-micro text-textMuted">
          {file.value.truncated ? "first " : ""}{file.value.bytes.toLocaleString()} bytes
        </span>
      {/if}
      {#if sessionId}
        <div class="gp-segmented shrink-0" data-size="sm" role="group" aria-label="What to show">
          <button
            type="button"
            class="gp-seg-btn"
            data-active={tab === "file"}
            aria-pressed={tab === "file"}
            onclick={() => (tab = "file")}>File</button
          >
          <button
            type="button"
            class="gp-seg-btn"
            data-active={tab === "diff"}
            aria-pressed={tab === "diff"}
            data-testid="mavi-remote-preview-diff"
            onclick={() => (tab = "diff")}>Diff</button
          >
        </div>
      {/if}
    </div>

    {#if !sessionId}
      <p class="text-meta text-textMuted" role="status">Resume this chat to read its files on {target.host}.</p>
    {:else if tab === "file"}
      {#if file.state === "reading"}
        {@render waiting("file")}
      {:else if file.state === "failed"}
        <p class="text-meta text-danger" role="alert">{file.why}</p>
      {:else if file.value.binary}
        <p class="text-meta text-textMuted">This is a binary file.</p>
      {:else}
        {#if file.value.truncated}
          <p class="text-micro text-textMuted">Only the start of the file is shown.</p>
        {/if}
        <pre class="gp-card max-h-96 overflow-auto whitespace-pre p-2.5 font-mono text-micro text-textPrimary">{file.value.content}</pre>
      {/if}
    {:else if diff === null || diff.state === "reading"}
      {@render waiting("diff")}
    {:else if diff.state === "failed"}
      <p class="text-meta text-danger" role="alert">{diff.why}</p>
    {:else if diff.value.binary}
      <p class="text-meta text-textMuted">A binary file changed.</p>
    {:else if diff.value.hunks.length === 0}
      <p class="text-meta text-textMuted">No textual difference against HEAD.</p>
    {:else}
      <MaviHunks hunks={diff.value.hunks} maxLines={400} />
      {#if diff.value.truncated}
        <p class="text-micro text-textMuted">The patch was cut at 256 KiB.</p>
      {/if}
    {/if}
  </div>
</Dialog>
