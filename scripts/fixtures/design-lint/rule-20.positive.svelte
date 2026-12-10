<script lang="ts">
  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
    }
  }
</script>

<div role="dialog" aria-modal="true" tabindex="-1" onkeydown={onKey}>
  <button type="button" onkeydown={(e) => e.key === 'Escape' && e.stopPropagation()}>Close</button>
</div>
