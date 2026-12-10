<script lang="ts">
  let urgent = $state(false);
</script>

<div role="dialog" aria-modal="true">raw modal</div>
<section role="alertdialog" aria-label="Confirm">raw alert</section>
<aside role={urgent ? "alertdialog" : "dialog"}>dynamic raw dialog</aside>
