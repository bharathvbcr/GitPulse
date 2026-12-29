<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether Waylode may read the conversations agents saved for a repository
   * and keep a searchable copy (`mavi_conversation_index` in `tools.json`). Off
   * unless the file says otherwise; the host checks it as well, and deletes the
   * copy when it is turned off.
   */
  import { maviClient } from "../mavi/client";
  import { getToolConfig, saveToolConfig, type ToolConfigView } from "../tools/externalTools";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let view = $state<ToolConfigView | null>(null);
  let busy = $state(false);
  let error = $state("");
  let note = $state("");

  /** Tells an open Mavi view. Loaded on demand: the store is not part of the start of the app. */
  async function tellMavi(change: (store: typeof import("../mavi/store.svelte").maviStore) => void) {
    try {
      change((await import("../mavi/store.svelte")).maviStore);
    } catch (err) {
      error = formatError(err);
    }
  }

  function show(read: ToolConfigView) {
    view = read;
    void tellMavi((store) => store.setConversationIndex(read.config?.mavi_conversation_index === true));
  }

  // Read again each time the section is opened: the file can be edited by hand.
  $effect(() => {
    if (!active) return;
    let current = true;
    getToolConfig().then(
      (read) => {
        if (current) show(read);
      },
      (err) => {
        if (current) error = formatError(err);
      },
    );
    return () => {
      current = false;
    };
  });

  async function choose(next: boolean) {
    if (!view) return;
    const base = view.config;
    busy = true;
    error = "";
    note = "";
    try {
      show(await saveToolConfig({ ...base, mavi_conversation_index: next }, base));
    } catch (err) {
      error = formatError(err);
      // It can be saved as off while the index could not be deleted.
      await getToolConfig().then(show, () => {});
    } finally {
      busy = false;
    }
  }

  async function deleteIndex() {
    busy = true;
    error = "";
    note = "";
    try {
      note = (await maviClient.deleteSessionIndex()) ? "Index deleted." : "There is no index.";
      await tellMavi((store) => store.closeSaved());
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Index saved agent conversations"
    disabled={busy || !view}
    checked={view?.config?.mavi_conversation_index === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. Adds <strong>Saved sessions</strong> to Manvi: the Claude Code and Codex conversations of the open
    repository, those you started in a terminal included. When you open that list, Waylode reads them from
    <code>~/.claude</code> (or <code>CLAUDE_CONFIG_DIR</code>) and Codex's folder and keeps a copy of the messages, up to
    512 KB each, in a private file in its own state folder. Secrets it recognises are removed first; others can remain.
    Nothing leaves this computer. Turning this off deletes the copy.
  </p>
  <button type="button" class="gp-btn mt-1.5" data-size="sm" disabled={busy} onclick={() => void deleteIndex()}>Delete index</button>
  <span class="text-textMuted text-micro ml-1.5" role="status">{note}</span>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
