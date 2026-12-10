<script lang="ts">
  import FormField from "./components/FormField.svelte";
  import SettingRow from "./components/SettingRow.svelte";
  let value = $state("");
  const fieldId = "dynamic-field";
</script>

<!-- Hidden input does not require a label -->
<input type="hidden" name="csrf" value="token" />

<!-- Direct aria-label -->
<input type="search" aria-label="Filter branches" bind:value />

<!-- Direct aria-labelledby -->
<span id="notes-heading">Notes</span>
<textarea aria-labelledby="notes-heading" bind:value></textarea>

<!-- Wrapping label -->
<label>
  Branch
  <input type="text" bind:value />
</label>

<!-- Matching label for (static and dynamic) -->
<label for="static-select">Mode</label>
<select id="static-select" bind:value>
  <option value="a">A</option>
</select>

<label for={fieldId}>Dynamic</label>
<input id={fieldId} type="text" bind:value />

<!-- FormField and SettingRow with wired id -->
<FormField label="Worktree path">
  {#snippet children({ id })}
    <input {id} type="text" bind:value />
  {/snippet}
</FormField>

<SettingRow label="Default new tab">
  {#snippet children({ id, describedBy })}
    <select {id} aria-describedby={describedBy} bind:value>
      <option value="shell">Shell</option>
    </select>
  {/snippet}
</SettingRow>
