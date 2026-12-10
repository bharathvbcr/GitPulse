<script lang="ts">
  let a = $state("");
  let b = $state("");
  let c = $state("");
  let d = $state("");
</script>

<!-- 1: bare textarea with only placeholder -->
<textarea class="gp-field-multi" placeholder="Notes…" bind:value={a}></textarea>

<!-- 2: empty aria-label does not count -->
<textarea class="gp-field-multi" aria-label="   " bind:value={b}></textarea>

<!-- 3: id that matches no <label for> -->
<label for="other-id">Other</label>
<textarea id="notes-id" class="gp-field-multi" bind:value={c}></textarea>

<!-- 4: bare textarea inside a non-label container -->
<div>
  <span>Description</span>
  <textarea class="gp-field-multi" bind:value={d}></textarea>
</div>
