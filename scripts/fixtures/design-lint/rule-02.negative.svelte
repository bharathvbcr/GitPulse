<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<h4 class="font-semibold font-medium font-normal">allowed weights</h4>
<span class="uppercase">uppercase without tracking is not a label</span>
<span class="tracking-tight">tracking without uppercase</span>
<span class={tone ? "uppercase" : "tracking-wide"}>exclusive branches never wear both</span>

<style>
  .a {
    font-weight: 600;
  }
  .b {
    font-weight: var(--w);
  }
  .c {
    text-transform: uppercase;
  }
</style>
