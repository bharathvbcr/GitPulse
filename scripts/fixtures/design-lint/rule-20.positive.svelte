<!-- Positive fixture for Rule 20: hand-rolled modal dialogs outside Dialog.svelte -->
<div role="dialog" aria-modal="true" aria-label="Custom modal">
  <p>Hand-rolled modal with string aria-modal.</p>
</div>

<section role="dialog" aria-modal={true} aria-label="Dynamic modal">
  <p>Hand-rolled modal with boolean aria-modal.</p>
</section>
