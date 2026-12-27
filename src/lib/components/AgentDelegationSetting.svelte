<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether a thread's agent may start and steer other threads by itself
   * (`mcp.delegation` in `tools.json`). Off unless the file says otherwise.
   * Delegating from a thread's own form does not need it.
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

  // The switch does nothing while a family it needs is off.
  const needed = $derived(
    (["terminal", "worktrees"] as const).filter((family) => view?.config?.mcp?.[family] === false),
  );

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
      view = await saveToolConfig({ ...base, mcp: { ...base.mcp, delegation: next } }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Let agents start other agent threads"
    disabled={busy || !view}
    checked={view?.config?.mcp?.delegation === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. On, an agent in a thread can start more threads of its own agent without asking you. There is no money
    limit: each one spends on your account until it finishes or you stop it. You can always delegate from a thread
    yourself.
  </p>
  {#if needed.length > 0}
    <p class="text-textMuted text-micro leading-snug mt-1">
      It has no effect now: the {needed.join(" and ")} tools, which it also needs, are off in <code>tools.json</code>.
    </p>
  {/if}
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
