<!-- Negative fixture for Rule 20: non-modal popovers, comments, and Dialog usage -->
<!-- <div role="dialog" aria-modal="true">commented out</div> -->

<div role="dialog" aria-label="Non-modal popover">
  <p>Popover without aria-modal="true" is allowed.</p>
</div>

<div role="dialog" aria-modal="false" aria-label="Explicit non-modal">
  <p>Explicit aria-modal="false" is allowed.</p>
</div>

<div aria-modal="true">
  <p>Missing role="dialog" is not flagged by rule 20.</p>
</div>
