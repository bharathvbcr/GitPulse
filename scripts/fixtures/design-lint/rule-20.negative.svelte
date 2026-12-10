<script lang="ts">
  import { modalDialog } from "../ui/modalDialog";
  let onClose = () => {};
  // e.key === "Escape" inside a comment must be ignored.
</script>

<div role="presentation" use:modalDialog={{ onClose }}>
  <div role="dialog" aria-modal="true" tabindex="-1">
    <p>Safe modal</p>
  </div>
</div>
