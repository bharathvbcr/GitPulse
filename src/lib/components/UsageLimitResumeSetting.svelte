<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether a Mavi thread that hit its usage limit continues by itself once the
   * limit has reset (`continue_after_usage_limit` in `tools.json`). Off unless
   * the file says otherwise.
   */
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

  // Read again each time the section is opened: the file can be edited by hand.
  $effect(() => {
    if (!active) return;
    let current = true;
    getToolConfig().then(
      (read) => {
        if (current) view = read;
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
    try {
      view = await saveToolConfig({ ...base, continue_after_usage_limit: next }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Continue Manvi threads after a usage limit resets"
    disabled={busy || !view}
    checked={view?.config?.continue_after_usage_limit === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. Sends "Continue from where you left off." with nobody present and uses your quota, at most 3 times in a
    row and only for a limit that resets within 6 hours. A thread keeps its own permission mode: one that doesn't ask will
    act with nobody watching. It also stops at the daily and per-session caps shown under Spend circuit breakers, which are
    on unless you turned them off. Local Claude Code and Codex threads only, while Waylode is open.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
