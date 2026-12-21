<script lang="ts">
  let actionError = "Failed";
  let notice = "Saved";
  let saveError = "Could not save";
  let commitError = "Commit failed";
  let hasError = true;
</script>

<div class="gp-notice" data-tone="danger" role="alert">Something went wrong.</div>
<div class="gp-notice" data-tone="danger" role={actionError ? "alert" : "status"}>{actionError ?? notice}</div>
<div class="gp-notice" data-tone="info">Informational notice.</div>
{#if saveError}
  <div class="text-danger text-xs" role="alert">{saveError}</div>
{/if}
{#if saveError}
  <div class="text-danger text-xs" aria-live="polite">{saveError}</div>
{/if}
{#if commitError}
  <div class="text-danger text-xs" aria-live="off">{commitError}</div>
{/if}
<div role="alert">
  {#if saveError}
    <p class="text-danger">{saveError}</p>
  {/if}
</div>
{#if hasError}
  <span class="text-danger">Failed</span>
{/if}
<span class="gp-chip" data-tone="danger">Error</span>
