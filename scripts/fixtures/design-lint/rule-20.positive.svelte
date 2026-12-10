<script lang="ts">
  import FormField from "./components/FormField.svelte";
  let value = $state("");
</script>

<!-- 1: bare input with only placeholder -->
<input type="text" placeholder="Search" bind:value />

<!-- 2: bare select -->
<select bind:value>
  <option value="a">A</option>
</select>

<!-- 3: bare textarea with empty aria-label -->
<textarea aria-label="   " bind:value></textarea>

<!-- 4: mismatched label for -->
<label for="other-id">Path</label>
<input id="actual-id" type="text" bind:value />

<!-- 5: FormField child that forgot to wire id -->
<FormField label="Worktree path">
  {#snippet children({ id })}
    <input type="text" bind:value />
  {/snippet}
</FormField>
