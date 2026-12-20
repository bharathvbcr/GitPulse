<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<div class="card"><span class="link-row tabular">layout classes</span></div>

<style>
  .card {
    padding: 0;
  }
  .link-row {
    display: flex;
  }
  .tabular {
    font-variant-numeric: tabular-nums;
  }
  .row:not(.chip) {
    gap: 0;
  }
  :global(.gp-seg-btn) {
    color: inherit;
  }
  @keyframes spin {
    from {
      opacity: 0;
    }
    to {
      opacity: 1;
    }
  }
</style>
