<script lang="ts">
  let error = "Failed to load";
  let saveError = "Could not save";
  let loadError = "Network timeout";
</script>

<div class="gp-notice" data-tone="danger">Something went wrong.</div>
<p class="gp-notice text-xs" data-tone="danger">{error}</p>
{#if saveError}
  <div class="text-danger text-xs">{saveError}</div>
{/if}
{#if loadError}
  <p class="bg-danger/10 text-danger">{loadError}</p>
{/if}
