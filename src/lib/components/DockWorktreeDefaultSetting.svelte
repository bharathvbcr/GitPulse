<script lang="ts">
  /**
   * Persisted preference controlling whether dock agent launches automatically
   * isolate each session in a sibling Git worktree (`dock_worktree_default`).
   *
   * On by default: launching an agent from the dock provisions a fresh sibling
   * worktree (`<repo>.wt-<slug>` on branch `wt/<slug>`) so parallel agents do
   * not collide in the shared checkout.
   */
  import { onMount } from "svelte";
  import { agentDefaultsStore, loadAgentDefaults, saveAgentDefaults } from "../stores/agentDefaultsStore";
  import { dockWorktreeDefault, withDockWorktreeDefault } from "../terminal/agentDefaults";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let busy = $state(false);
  let error = $state("");
  let loaded = false;

  const view = $derived($agentDefaultsStore);
  const chosen = $derived(dockWorktreeDefault(view.defaults));

  function load() {
    if (loaded) return;
    loaded = true;
    void loadAgentDefaults();
  }

  onMount(() => {
    if (active) load();
  });

  $effect(() => {
    if (active) load();
  });

  async function choose(next: boolean) {
    if (next === chosen) return;
    busy = true;
    error = "";
    try {
      await saveAgentDefaults(withDockWorktreeDefault(view.defaults, next));
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Isolate dock agents in worktrees by default"
    ariaLabel="Isolate dock agents in worktrees by default"
    disabled={busy}
    checked={chosen}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1" data-testid="dock-worktree-default-note">
    On by default: starting an agent from the dock creates a sibling Git worktree
    (<code>&lt;repository&gt;.wt-&lt;slug&gt;</code> on branch <code>wt/&lt;slug&gt;</code>) so parallel agents do
    not edit the same worktree. When off, Waylode warns before starting another agent in a busy worktree.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
