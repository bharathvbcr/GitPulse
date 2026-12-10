<FieldShell shape="rect">
  <input type="text" class="bg-transparent outline-none" />
</FieldShell>

<div class="gp-field">
  <input type="text" class="bg-transparent outline-hidden" />
</div>

<textarea class="gp-field-multi outline-hidden"></textarea>

<div class="focus-within:border-(--field-focus-edge)">
  <input type="text" class="bg-transparent focus:outline-hidden" />
</div>

<input type="text" class="bg-transparent focus:outline-hidden focus:border-(--field-focus-edge)" />

<div class="custom-wrap">
  <input type="text" class="custom-input" />
</div>

<style>
  .custom-wrap:focus-within {
    border-color: rgb(var(--c-accent));
  }
  .custom-input {
    outline: none;
  }
</style>
