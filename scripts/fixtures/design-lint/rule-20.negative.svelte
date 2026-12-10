<script lang="ts">
  import Dialog from "$lib/components/Dialog.svelte";
</script>

<!-- <div role="dialog">commented out</div> -->
<Dialog title="Shared modal" onclose={() => {}}>ok</Dialog>
<Dialog role="alertdialog" title="Shared alert" onclose={() => {}}>ok</Dialog>
<div role="menu">menu</div>
<div role="region" aria-label="Details">region</div>
