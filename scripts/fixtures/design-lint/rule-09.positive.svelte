<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<div class="transition-all">all</div>
<div class="transition-[width]">width</div>
<div class="transition-[height,opacity]">height with opacity</div>
<div class="transition-shadow">shadow</div>

<style>
  .a {
    transition: all var(--gp-dur-fast);
  }
  .b {
    transition-property: margin-left;
  }
</style>
