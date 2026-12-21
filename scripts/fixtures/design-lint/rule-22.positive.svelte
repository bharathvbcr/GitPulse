<script lang="ts">
  let rows = [{ name: "a.ts" }];
  function select(_r: { name: string }) {}
  function onKey(_e: KeyboardEvent) {}
</script>

<table>
  <tbody>
    {#each rows as row}
      <tr onclick={() => select(row)}><td>{row.name}</td></tr>
      <tr tabindex="0" onclick={() => select(row)}><td>{row.name}</td></tr>
      <tr onkeydown={onKey} onclick={() => select(row)}><td>{row.name}</td></tr>
    {/each}
  </tbody>
</table>
