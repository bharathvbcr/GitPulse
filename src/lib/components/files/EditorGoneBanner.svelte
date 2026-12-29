<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { copyText } from "../../desktop/clipboard";
  import { saveDraftAsNewFile } from "../../files/openDocuments";
  import { askText } from "../../stores/modalStore";
  import { formatError } from "../../ui/formatError";

  /** Shown over the editor of a draft whose file can no longer be read. */
  let {
    repo,
    path,
    error,
    draft,
    canSaveAs = true,
    onSaved,
  }: {
    repo: string;
    path: string;
    /** Why the file could not be read. */
    error: string;
    draft: string;
    /** False in a plain folder, where the editor makes no files. */
    canSaveAs?: boolean;
    /** The draft was written to `as`. */
    onSaved: (as: string) => void;
  } = $props();

  let busy = $state(false);
  // Kept with what it was said about: one banner serves whichever file is shown.
  let note = $state({ about: "", text: "" });
  const about = $derived(`${repo}\0${path}\0${draft}`);
  const said = $derived(note.about === about ? note.text : "");

  async function copy() {
    const asked = about;
    const text = (await copyText(draft)) ? "Copied." : "Couldn't copy to the clipboard.";
    note = { about: asked, text };
  }

  async function saveAs() {
    // Read before the question: the pane can show another file while it is up.
    const from = { repo, path, about };
    const name = await askText({
      title: "Save as a new file",
      message: "A path in this checkout. A file that exists is not replaced.",
      initialValue: from.path,
      confirmLabel: "Save",
    });
    if (name === null || !name.trim()) return;
    busy = true;
    note = { about: "", text: "" };
    try {
      onSaved(await saveDraftAsNewFile(from.repo, from.path, name.trim()));
    } catch (err: unknown) {
      note = { about: from.about, text: formatError(err) };
    } finally {
      busy = false;
    }
  }
</script>

<div class="shrink-0 bg-warn/15 px-3 py-2 text-xs" role="alert" data-testid="editor-gone">
  <div class="flex flex-wrap items-center gap-2">
    <span class="font-semibold text-warn">File unavailable</span>
    <span class="min-w-0 flex-1 text-textMuted wrap-break-word">
      {path} can't be read: {error}. Your unsaved text is kept here and nothing was written.
    </span>
    <button type="button" class="gp-btn" data-size="sm" onclick={() => void copy()}>Copy</button>
    {#if canSaveAs}
      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void saveAs()}>
        Save as new file
      </button>
    {/if}
  </div>
  {#if said}
    <p class="mt-1 text-textMuted" role="status">{said}</p>
  {/if}
</div>
