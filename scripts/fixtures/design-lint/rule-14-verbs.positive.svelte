<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<button class="gp-btn" onclick={go}>Retry</button>
<button onclick={go}>{busy ? "Reloading…" : "Reload"}</button>
<a href="/x">Recheck the setup</a>
<div role="menuitem">Launch</div>
<Chip label="Retry search" />
<span class="gp-chip">Organise files</span>
<button title="Retry the fetch" aria-label="Retry">x</button>
