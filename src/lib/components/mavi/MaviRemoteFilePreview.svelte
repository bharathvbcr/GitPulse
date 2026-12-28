<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Read-only remote file preview drawer/modal for SSH Mavi threads.
   * Reads bounded, secret-redacted file content via `cmd_mavi_read_remote_file`
   * and optional diff via `cmd_mavi_file_diff` when a session id is available.
   */
  import FileCode2 from "@lucide/svelte/icons/file-code-2";
  import GitCompareArrows from "@lucide/svelte/icons/git-compare-arrows";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import Server from "@lucide/svelte/icons/server";
  import TriangleAlert from "@lucide/svelte/icons/triangle-alert";
  import X from "@lucide/svelte/icons/x";
  import { parsePatch } from "../../mavi/changes";
  import { maviClient } from "../../mavi/client";
  import type { MaviHunk, MaviRemoteFileRead } from "../../mavi/types";
  import MaviHunks from "./MaviHunks.svelte";

  let {
    host,
    dir,
    path,
    sessionId = null,
    onClose,
  }: {
    host: string;
    dir: string;
    path: string;
    sessionId?: string | null;
    onClose: () => void;
  } = $props();

  let tab = $state<"file" | "diff">("file");
  let loadingFile = $state(false);
  let fileResult = $state<MaviRemoteFileRead | null>(null);
  let fileError = $state<string | null>(null);

  let loadingDiff = $state(false);
  let diffResult = $state<{ hunks: MaviHunk[]; binary: boolean; truncated: boolean } | null>(null);
  let diffError = $state<string | null>(null);

  let fileLoadGen = 0;
  $effect(() => {
    const h = host;
    const d = dir;
    const p = path;
    const gen = ++fileLoadGen;
    loadingFile = true;
    fileError = null;
    fileResult = null;
    void maviClient
      .readRemoteFile(h, d, p)
      .then((res) => {
        if (gen !== fileLoadGen) return;
        fileResult = res;
      })
      .catch((err: unknown) => {
        if (gen !== fileLoadGen) return;
        fileError = err instanceof Error ? err.message : String(err);
      })
      .finally(() => {
        if (gen === fileLoadGen) loadingFile = false;
      });
  });

  let diffLoadGen = 0;
  $effect(() => {
    if (tab !== "diff" || !sessionId) return;
    const sid = sessionId;
    const p = path;
    const gen = ++diffLoadGen;
    loadingDiff = true;
    diffError = null;
    diffResult = null;
    void maviClient
      .fileDiff(sid, p)
      .then((diff) => {
        if (gen !== diffLoadGen) return;
        const parsed = parsePatch(diff.patch);
        diffResult = { ...parsed, truncated: diff.truncated };
      })
      .catch((err: unknown) => {
        if (gen !== diffLoadGen) return;
        diffError = err instanceof Error ? err.message : String(err);
      })
      .finally(() => {
        if (gen === diffLoadGen) loadingDiff = false;
      });
  });

  function onKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

<div
  class="fixed inset-0 z-50 flex items-center justify-end bg-black/50 backdrop-blur-[1px]"
  role="presentation"
  onclick={(e) => {
    if (e.target === e.currentTarget) onClose();
  }}
>
  <div
    class="mavi-remote-preview flex h-full w-full max-w-3xl flex-col border-l border-borderSubtle bg-surfacePrimary shadow-2xl"
    role="dialog"
    aria-modal="true"
    aria-label="Remote file preview"
  >
    <header class="flex items-center gap-2 border-b border-borderSubtle px-4 py-3">
      <FileCode2 size={15} class="shrink-0 text-textMuted" aria-hidden="true" />
      <div class="min-w-0 flex-1">
        <div class="truncate text-sm font-medium text-textPrimary" title={path}>{path}</div>
        <div class="flex items-center gap-1.5 text-micro text-textMuted">
          <Server size={11} aria-hidden="true" />
          <span class="truncate">{host}:{dir}</span>
          {#if fileResult}
            <span>· {fileResult.sizeBytes.toLocaleString()} B</span>
          {/if}
        </div>
      </div>

      {#if sessionId}
        <div class="gp-segmented shrink-0" role="group" aria-label="Preview mode">
          <button
            type="button"
            class="gp-seg-btn"
            data-active={tab === "file"}
            onclick={() => (tab = "file")}
          >
            File
          </button>
          <button
            type="button"
            class="gp-seg-btn inline-flex items-center gap-1"
            data-active={tab === "diff"}
            onclick={() => (tab = "diff")}
          >
            <GitCompareArrows size={11} aria-hidden="true" />
            <span>Diff</span>
          </button>
        </div>
      {/if}

      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Close remote preview"
        title="Close remote preview"
        onclick={onClose}
      >
        <X size={15} aria-hidden="true" />
      </button>
    </header>

    <div class="min-h-0 flex-1 overflow-auto p-4">
      {#if tab === "file"}
        {#if loadingFile}
          <p class="flex items-center gap-2 text-xs text-textMuted">
            <LoaderCircle size={13} class="animate-spin" aria-hidden="true" />
            <span>Reading remote file…</span>
          </p>
        {:else if fileError}
          <p class="gp-notice text-xs" data-tone="danger">
            <TriangleAlert size={13} class="mr-1.5 inline align-text-bottom" aria-hidden="true" />
            {fileError}
          </p>
        {:else if fileResult}
          {#if fileResult.truncated}
            <p class="gp-notice mb-3 text-micro" data-tone="warn">
              Preview truncated to the first 256 KiB. Secrets are redacted before display.
            </p>
          {/if}
          <pre class="overflow-x-auto rounded border border-borderSubtle bg-surfaceSecondary p-3 font-mono text-xs leading-relaxed text-textPrimary">{fileResult.content}</pre>
        {/if}
      {:else if loadingDiff}
        <p class="flex items-center gap-2 text-xs text-textMuted">
          <LoaderCircle size={13} class="animate-spin" aria-hidden="true" />
          <span>Reading remote diff…</span>
        </p>
      {:else if diffError}
        <p class="gp-notice text-xs" data-tone="danger">{diffError}</p>
      {:else if diffResult}
        {#if diffResult.binary}
          <p class="text-xs text-textMuted">Binary file.</p>
        {:else if diffResult.hunks.length === 0}
          <p class="text-xs text-textMuted">No diff against HEAD.</p>
        {:else}
          <MaviHunks hunks={diffResult.hunks} truncated={diffResult.truncated} />
        {/if}
      {/if}
    </div>
  </div>
</div>
