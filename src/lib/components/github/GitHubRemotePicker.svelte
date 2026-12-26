<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Which GitHub repository a checkout with several remotes works with: the
   * fork (`origin`) or its parent (`upstream`). Shown only when there is a
   * choice. The choice is git's own `gh repo set-default` setting.
   */
  import type { GitHubRemoteOption } from "../../github/types";

  let {
    remotes,
    disabled = false,
    onChoose,
  }: {
    remotes: GitHubRemoteOption[];
    disabled?: boolean;
    onChoose: (name: string) => void;
  } = $props();

  const selected = $derived(remotes.find((remote) => remote.selected)?.name ?? "");

  function choose(event: Event & { currentTarget: HTMLSelectElement }) {
    const name = event.currentTarget.value;
    // The list keeps saying what is in use until the change has been made.
    event.currentTarget.value = selected;
    if (name !== selected) onChoose(name);
  }
</script>

{#if remotes.length > 1}
  <select
    class="gp-select"
    data-size="sm"
    aria-label="GitHub repository"
    title="The repository pull requests, issues and workflows come from. gh in a terminal uses the same one."
    value={selected}
    {disabled}
    onchange={choose}
  >
    {#each remotes as remote (remote.name)}
      <option value={remote.name}>{remote.name}: {remote.owner}/{remote.repo}</option>
    {/each}
  </select>
{/if}
