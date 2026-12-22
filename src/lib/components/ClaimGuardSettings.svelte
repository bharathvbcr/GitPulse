<script lang="ts">
  /**
   * Claim-guard posture controls (`shared_checkout_guard` and
   * `cross_worktree_claim_guard` in `tools.json`), defaulting to `ask`.
   *
   * Governs how `collision-guard` responds when another live agent session holds
   * a fresh (< 5 min) claim on the same file in a shared checkout or across
   * sibling worktrees.
   */
  import SettingSegment from "./SettingSegment.svelte";
  import { explainError } from "../workbench/client";
  import { loadOnce } from "../settings/loadOnce";
  import {
    getClaimGuardSettings,
    saveClaimGuardSettings,
    type ClaimGuardSettingsView,
  } from "../diff/turnCheckpoints";
  import type { SharedCheckoutGuardMode } from "../tools/externalTools";

  let { active = true }: { active?: boolean } = $props();

  const GUARD_OPTIONS: readonly { value: SharedCheckoutGuardMode; label: string; title: string }[] = [
    {
      value: "off",
      label: "Off",
      title: "Do not prompt because a live session holds a claim",
    },
    {
      value: "ask",
      label: "Ask",
      title: "Ask for confirmation before editing a claimed file (Default)",
    },
    {
      value: "enforce",
      label: "Enforce",
      title: "Deny concurrent edits to claimed files, even in bypass-permissions mode",
    },
  ];

  let settings = $state<ClaimGuardSettingsView>({
    shared_checkout_guard: "ask",
    cross_worktree_claim_guard: "ask",
  });
  let busy = $state(false);
  let error = $state("");

  async function load() {
    busy = true;
    error = "";
    try {
      settings = await getClaimGuardSettings();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function updateGuard(
    field: keyof ClaimGuardSettingsView,
    next: SharedCheckoutGuardMode,
  ) {
    if (busy || settings[field] === next) return;
    busy = true;
    error = "";
    try {
      settings = await saveClaimGuardSettings({
        ...settings,
        [field]: next,
      });
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  const loader = loadOnce(load);
  $effect(() => {
    if (active) loader.request();
  });
</script>

<div class="space-y-3 text-meta" data-testid="claim-guard-settings">
  <div class="space-y-1.5">
    <div class="text-textPrimary text-meta font-medium">Shared worktree claim guard</div>
    <SettingSegment
      ariaLabel="Shared worktree claim guard"
      options={GUARD_OPTIONS}
      value={settings.shared_checkout_guard}
      disabled={busy}
      onselect={(next) => void updateGuard("shared_checkout_guard", next)}
    />
    <p class="text-textMuted text-micro leading-snug">
      When another live agent session in the same worktree holds a fresh claim on a file:
      <strong>Ask</strong> (default) prompts before editing, <strong>Enforce</strong> blocks
      concurrent overwrites even under bypass-permissions, and <strong>Off</strong> keeps an
      advisory notice only.
    </p>
  </div>

  <div class="space-y-1.5">
    <div class="text-textPrimary text-meta font-medium">Cross-worktree claim guard</div>
    <SettingSegment
      ariaLabel="Cross-worktree claim guard"
      options={GUARD_OPTIONS}
      value={settings.cross_worktree_claim_guard}
      disabled={busy}
      onselect={(next) => void updateGuard("cross_worktree_claim_guard", next)}
    />
    <p class="text-textMuted text-micro leading-snug">
      When a live agent session in a sibling worktree holds a fresh claim on the same path:
      <strong>Ask</strong> (default) prompts before editing, <strong>Enforce</strong> blocks
      divergent parallel edits, and <strong>Off</strong> does neither. A file that an agent in
      another worktree has declared as its own is asked about even then, unless both have named the
      symbols they change and these differ, or your agent runs without permission prompts.
    </p>
  </div>

  {#if error}
    <p class="text-warn text-micro" role="alert" data-testid="claim-guard-error">{error}</p>
    <button
      type="button"
      class="gp-btn text-meta px-2 py-0.5"
      disabled={busy}
      onclick={() => loader.retry()}
    >
      Try again
    </button>
  {/if}
</div>
