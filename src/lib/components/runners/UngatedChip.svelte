<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import { UNGATED_BADGE, UNGATED_EXPLANATION } from "../../runners/client";
</script>

<span class="gp-chip" data-tone="warn" title={UNGATED_EXPLANATION} data-testid="ungated-chip">
  <ShieldAlert size={10} />
  {UNGATED_BADGE}
</span>
