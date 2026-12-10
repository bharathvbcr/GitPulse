<script lang="ts">
  /**
   * Contextual inline setup prompt for optional DevCouncil and Manvi CLIs.
   *
   * Mounted inside agent surfaces (Agents plane, Mavi view) instead of as a
   * global floating card on repository open, so core Git workflows stay
   * unobstructed while optional tool and MCP setup remains one click away.
   */
  import { Wrench, X } from "@lucide/svelte";
  import {
    onboardingStore,
    openSetupWizard,
  } from "../../tools/onboardingStore";

  let {
    class: extraClass = "",
  }: {
    class?: string;
  } = $props();

  const toolsStatus = onboardingStore.status;
  let dismissed = $state(false);

  const missingTools = $derived(
    Boolean($toolsStatus && (!$toolsStatus.devmap.installed || !$toolsStatus.manvi.installed)),
  );
</script>

{#if missingTools && !dismissed}
  <section
    class="gp-notice shrink-0 flex flex-wrap items-center justify-between gap-3 {extraClass}"
    data-tone="info"
    data-testid="optional-tools-setup-banner"
    aria-label="DevCouncil and Manvi setup"
  >
    <div class="flex items-start gap-2 min-w-0 flex-1">
      <Wrench size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" aria-hidden="true" />
      <div class="min-w-0 space-y-0.5">
        <div class="text-xs font-semibold text-textPrimary">DevCouncil &amp; Manvi setup</div>
        <p class="text-meta text-textMuted leading-relaxed">
          Install DevCouncil (DevMap + Analysis suite) and Manvi in one step, or connect Claude Code, Codex, and Cursor to Waylode's MCP server — core Git works without either.
        </p>
      </div>
    </div>
    <div class="flex flex-wrap items-center gap-2 shrink-0">
      <button
        type="button"
        class="gp-btn text-meta px-2 py-0.5"
        onclick={() => openSetupWizard("devmap", "explain")}
      >
        Install DevCouncil &amp; Manvi
      </button>
      <button
        type="button"
        class="gp-btn text-meta px-2 py-0.5"
        onclick={() => openSetupWizard("devmap", "connect")}
      >
        Connect agent
      </button>
      <button
        type="button"
        class="gp-icon-btn"
        data-size="sm"
        aria-label="Dismiss optional tools setup banner"
        title="Dismiss"
        onclick={() => (dismissed = true)}
      >
        <X size={12} />
      </button>
    </div>
  </section>
{/if}
