<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<div class="animate-[gp-slide_200ms_ease-out]">arbitrary animation with literals</div>
<div class="motion-safe:animate-[gp-slide_var(--gp-dur-base)_var(--gp-ease-out)]">arbitrary animation on tokens</div>
<div class="[animation:gp-slide_var(--gp-dur-base)]">arbitrary animation property</div>
<div class="transition-[max-height_var(--gp-dur-base)]">layout property with a token duration</div>
<div class="md:transition-[opacity,width]">width after a variant</div>
<div class="[transition:height_var(--gp-dur-base)]">arbitrary transition property</div>
<div class="[transition-property:margin-inline-start,padding-inline]">logical layout properties</div>
<div class="transition-[inline-size]">logical size</div>
