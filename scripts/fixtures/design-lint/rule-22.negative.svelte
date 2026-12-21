<script lang="ts">
  let rows = [{ name: "a.ts" }];
  let rowProps = {};
  function select(_r: { name: string }) {}
  function onKey(_e: KeyboardEvent, _r: { name: string }) {}
</script>

<table>
  <tbody>
    {#each rows as row}
      <tr tabindex="0" onclick={() => select(row)} onkeydown={(e) => onKey(e, row)}><td>{row.name}</td></tr>
      <tr onclick={() => select(row)}><td><button type="button">Open</button></td></tr>
      <tr onclick={() => select(row)}><td><a href="/file">View</a></td></tr>
      <tr><td>Static row</td></tr>
      <tr {...rowProps} onclick={() => select(row)}><td>Spread row</td></tr>
    {/each}
  </tbody>
</table>
