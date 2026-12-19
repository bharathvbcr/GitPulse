<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<p>Retry later if the network is down.</p>
<h2>Reload behaviour</h2>
<button class="gp-btn" onclick={go}>Try again</button>
<button onclick={go}>Nothing to reload</button>
<button onclick={go}>{label}</button>
<button onclick={go} aria-label={`Refresh ${name}`}>x</button>
<div class="note">Launch pad</div>
