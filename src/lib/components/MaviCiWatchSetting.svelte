<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether the CI watch also follows the branches of Mavi threads
   * (`ci_watch.mavi_branches` in `tools.json`). Off unless the file says
   * otherwise.
   */
  import { featureStore } from "../features/featureStore";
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

  // The switch does nothing while the watch itself is off.
  const watchOff = $derived($featureStore.disabled.includes("bg:ci-watch"));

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
      view = await saveToolConfig({ ...base, ci_watch: { ...base.ci_watch, mavi_branches: next } }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Tell me when CI finishes on a Manvi thread's branch"
    disabled={busy || !view}
    checked={view?.config?.ci_watch?.mavi_branches === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. On, Waylode asks GitHub through your gh sign-in about repositories with a recent Manvi worktree thread,
    up to every 30 seconds while a run is moving.
  </p>
  {#if watchOff}
    <p class="text-textMuted text-micro leading-snug mt-1">
      It has no effect now: CI watching is turned off in Features.
    </p>
  {/if}
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
