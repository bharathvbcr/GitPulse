<script lang="ts">
  import Textarea from "./Textarea.svelte";
  let value = $state("");
  const fieldId = "dynamic-notes";
  const labelText = "Commit message";
</script>

<!-- 1: static aria-label -->
<textarea class="gp-field-multi" aria-label="Notes" bind:value></textarea>

<!-- 2: dynamic aria-label -->
<textarea class="gp-field-multi" aria-label={labelText} bind:value></textarea>

<!-- 3: aria-labelledby -->
<h2 id="desc-heading">Description</h2>
<textarea class="gp-field-multi" aria-labelledby="desc-heading" bind:value></textarea>

<!-- 4: wrapped in <label> -->
<label>
  <span>Details</span>
  <textarea class="gp-field-multi" bind:value></textarea>
</label>

<!-- 5: paired with static <label for> -->
<label for="static-id">Summary</label>
<textarea id="static-id" class="gp-field-multi" bind:value></textarea>

<!-- 6: paired with dynamic <label for={fieldId}> -->
<label for={fieldId}>Dynamic summary</label>
<textarea id={fieldId} class="gp-field-multi" bind:value></textarea>

<!-- 7: shared Textarea primitive -->
<Textarea label="Shared primitive" bind:value />
