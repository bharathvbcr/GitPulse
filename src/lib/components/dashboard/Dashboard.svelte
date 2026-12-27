<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import AgentsCard from "./AgentsCard.svelte";
  import BranchesCard from "./BranchesCard.svelte";
  import GitHubCards from "./GitHubCards.svelte";
  import TasksCard from "./TasksCard.svelte";
  import { featureStore } from "../../features/featureStore";
  import { sectionDisabled, surfaceDisabled } from "../../features/clamp";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  /**
   * Everything about one repository at a glance. Each card is its own source,
   * so one that is slow or failing leaves the others standing. A card whose
   * page is turned off in Settings → Features is not drawn: its door would
   * lead nowhere.
   */
  let { loading = false }: { loading?: boolean } = $props();

  // One clock for every "3h ago" and deadline on the page.
  let now = $state(Date.now());
  $effect(() => createAdaptiveTimer(() => { now = Date.now(); }, 60_000));

  const off = $derived($featureStore.disabled);
</script>

<div class="grid w-full min-w-0 gap-3 @2xl:grid-cols-2 @5xl:grid-cols-3" data-dashboard>
  {#if !sectionDisabled("work", "remote", off)}<GitHubCards {loading} {now} />{/if}
  {#if !sectionDisabled("work", "tasks", off)}<TasksCard {now} />{/if}
  {#if !surfaceDisabled("agents", off)}<AgentsCard {now} />{/if}
  <BranchesCard remote={false} {now} />
  <BranchesCard remote={true} {now} />
</div>
