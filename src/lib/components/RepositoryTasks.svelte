<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { currentRepoPath } from "../stores/repoStore";
  import TaskBoard from "./TaskBoard.svelte";
  let { active = true }: { active?: boolean } = $props();
</script>
<!-- `$currentRepoPath`, never `$repoStore.currentPath`: a member read passed
     as a prop is not memoized, and TaskBoard re-initialized (registration and
     catalog IPC, "loading" back on) on every repoStore publish. -->
<div class="repo-tasks">
  <TaskBoard repositoryPath={$currentRepoPath} {active} />
</div>
<style>
  .repo-tasks{position:relative;display:flex;flex:1;min-height:0;min-width:0}
</style>
