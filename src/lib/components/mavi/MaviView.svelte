<script lang="ts">
  /**
   * Mavi conversations now live inside the unified master-detail Agents
   * workspace (`AgentsView.svelte`). This component remains as a thin
   * compatibility wrapper so any legacy import renders the unified workspace.
   */
  import AgentsView from "../AgentsView.svelte";
</script>

<AgentsView />
