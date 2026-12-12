<script lang="ts">
  import { ShieldAlert } from "@lucide/svelte";
  import { UNGATED_BADGE, UNGATED_EXPLANATION } from "$waylode-lib/runners/client";
</script>

<span class="gp-chip" data-tone="warn" title={UNGATED_EXPLANATION} data-testid="ungated-chip">
  <ShieldAlert size={10} />
  {UNGATED_BADGE}
</span>
