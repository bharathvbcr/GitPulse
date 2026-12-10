<script lang="ts">
  import {
    AlertTriangle,
    Check,
    Focus,
    Pin,
    PinOff,
    Settings,
    SlidersHorizontal,
  } from "@lucide/svelte";
  import { portal } from "../dom/portal";
  import { popover, popoverExit } from "../ui/popover";
  import { LAYERS } from "../ui/layers";
  import { interfaceStore } from "../stores/interfaceStore";
  import { focusModeStore } from "../stores/focusModeStore";
  import { repoStore } from "../stores/repoStore";
  import { displayName } from "../repos/paths";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import {
    PROFILE_SCHEMA_ID,
    WORKSPACE_PRESETS,
    describeProfileGeometry,
    validateProfileImport,
  } from "../settings/profiles";
  import { layoutCoordinator } from "../settings/layoutCoordinator";

  let {
    anchorEl,
    onClose,
  }: {
    anchorEl: HTMLElement | null;
    onClose: () => void;
  } = $props();

  let statusNote = $state<string | null>(null);
  let errorNote = $state<string | null>(null);
  let busy = $state(false);

  const activeTab = $derived(
    $repoStore.activeTabId && $repoStore.currentPath
      ? { id: $repoStore.activeTabId, label: displayName($repoStore.currentPath) }
      : null,
  );
  const pinnedProfileId = $derived($layoutCoordinator.pinnedProfileId);
  const featureMismatch = $derived($layoutCoordinator.featureMismatch);
  const effectiveProfileId = $derived(pinnedProfileId ?? $interfaceStore.activeProfileId);

  function toggleFocus() {
    focusModeStore.toggle();
    onClose();
  }

  function togglePinCurrentRepo() {
    if (!activeTab) return;
    statusNote = null;
    errorNote = null;
    if (pinnedProfileId) {
      layoutCoordinator.pinProfileToActiveRepo(null);
      statusNote = `Unpinned layout for ${activeTab.label}.`;
    } else {
      const targetId = $interfaceStore.activeProfileId ?? WORKSPACE_PRESETS[0].id;
      layoutCoordinator.pinProfileToActiveRepo(targetId);
      statusNote = `Pinned layout to ${activeTab.label}.`;
    }
  }

  async function selectProfile(profileId: string) {
    statusNote = null;
    errorNote = null;
    if (pinnedProfileId && activeTab) {
      layoutCoordinator.pinProfileToActiveRepo(profileId);
      statusNote = `Pinned to ${activeTab.label}.`;
      return;
    }
    busy = true;
    try {
      const res = await layoutCoordinator.applyProfileGlobally(profileId);
      if (!res.ok) {
        errorNote = res.error ?? "Profile could not be applied.";
      } else {
        onClose();
      }
    } finally {
      busy = false;
    }
  }

  function togglePinProfile(profileId: string) {
    if (!activeTab) return;
    statusNote = null;
    errorNote = null;
    if (pinnedProfileId === profileId) {
      layoutCoordinator.pinProfileToActiveRepo(null);
      statusNote = `Unpinned layout for ${activeTab.label}.`;
    } else {
      layoutCoordinator.pinProfileToActiveRepo(profileId);
      statusNote = `Pinned to ${activeTab.label}.`;
    }
  }

  async function applyGlobalFeatures() {
    busy = true;
    statusNote = null;
    errorNote = null;
    try {
      const res = await layoutCoordinator.applyPinnedFeaturesGlobally();
      if (!res.ok) {
        errorNote = res.error ?? "Could not update global features.";
      } else {
        statusNote = "Applied profile feature settings globally.";
      }
    } finally {
      busy = false;
    }
  }

  function openProfilesSettings() {
    onClose();
    if (typeof window !== "undefined") {
      window.dispatchEvent(
        new CustomEvent("waylode:open-settings", { detail: { section: "profiles" } }),
      );
    }
  }

  function savedProfileSummary(payload: Record<string, unknown>, name: string): string {
    const validated = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name,
      settings: payload,
    });
    if (!validated.ok) return "";
    return describeProfileGeometry(validated.patch).slice(0, 3).join(" · ");
  }
</script>

<div
  use:portal
  use:popover={{
    anchor: { kind: "element", element: anchorEl, gap: 6, align: "end" },
    estimate: { width: 304, height: 340 },
    inset: 8,
    dismiss: {
      inside: '[data-workspace-layout-popover], [data-testid="workspace-layout-switcher"]',
      pointer: "pointerdown",
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture",
    },
    onDismiss: () => onClose(),
  }}
  out:popoverExit
  data-workspace-layout-popover
  data-testid="workspace-layout-popover"
  role="dialog"
  aria-label="Workspace layout switcher"
  class="fixed w-80 max-w-[calc(100vw-16px)] gp-menu gp-pop p-2 text-meta font-sans text-textPrimary flex flex-col gap-1.5"
  style:z-index={LAYERS.POPOVER}
>
  <button
    type="button"
    class="gp-menu-item justify-between! py-1.5! {$focusModeStore.active
      ? 'bg-accent/15 text-accent'
      : ''}"
    data-testid="agent-focus-toggle"
    aria-pressed={$focusModeStore.active}
    onclick={toggleFocus}
  >
    <span class="flex items-center gap-2 min-w-0">
      <Focus size={13} aria-hidden="true" />
      <span class="font-medium truncate">
        {$focusModeStore.active ? "Exit Agent Focus" : "Agent Focus"}
      </span>
    </span>
    <span class="text-micro font-mono text-textMuted shrink-0">
      {shortcutTextLabel("⌘⇧Z", $hostPlatform.os)}
    </span>
  </button>

  {#if activeTab}
    <button
      type="button"
      class="gp-menu-item justify-between! py-1.5! {pinnedProfileId
        ? 'bg-accent/10 text-accent'
        : ''}"
      data-testid="layout-pin-repo-toggle"
      aria-pressed={Boolean(pinnedProfileId)}
      onclick={togglePinCurrentRepo}
    >
      <span class="flex items-center gap-2 min-w-0">
        {#if pinnedProfileId}
          <Pin size={13} aria-hidden="true" />
        {:else}
          <PinOff size={13} aria-hidden="true" />
        {/if}
        <span class="truncate">
          {pinnedProfileId
            ? `Pinned to ${activeTab.label}`
            : `Pin layout to ${activeTab.label}`}
        </span>
      </span>
      <span class="text-micro text-textMuted shrink-0">
        {pinnedProfileId ? "Unpin" : "Pin"}
      </span>
    </button>
  {/if}

  {#if featureMismatch}
    <div
      class="rounded-lg border border-warn/35 bg-warn/10 px-2.5 py-2 text-micro text-textPrimary flex flex-col gap-1.5"
      data-testid="layout-feature-mismatch"
      role="status"
    >
      <div class="flex items-start gap-1.5">
        <AlertTriangle size={12} class="text-warn shrink-0 mt-0.5" aria-hidden="true" />
        <span class="leading-snug">
          <strong>{featureMismatch.profileName}</strong> layout is pinned to this repository, while
          global feature settings stay unchanged.
        </span>
      </div>
      <button
        type="button"
        class="gp-btn self-start"
        data-size="sm"
        disabled={busy}
        onclick={() => void applyGlobalFeatures()}
      >
        Apply global features
      </button>
    </div>
  {/if}

  <div class="gp-menu-sep" role="separator"></div>

  <div class="px-1.5 pt-0.5 gp-label">
    Layout presets
  </div>
  <div class="flex flex-col gap-0.5">
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const isCurrent = effectiveProfileId === preset.id}
      {@const isPinned = pinnedProfileId === preset.id}
      <div class="flex items-center gap-1">
        <button
          type="button"
          class="gp-menu-item flex-1 min-w-0 flex-col! items-stretch! gap-0.5 py-1.5! {isCurrent
            ? 'bg-accent/12'
            : ''}"
          data-testid="layout-preset-{preset.id}"
          disabled={busy}
          onclick={() => void selectProfile(preset.id)}
        >
          <span class="flex items-center justify-between gap-1.5 w-full">
            <span class="font-medium truncate">{preset.name}</span>
            {#if isCurrent}
              <Check size={12} class="text-accent shrink-0" aria-hidden="true" />
            {/if}
          </span>
          <span class="text-micro text-textMuted truncate">
            {describeProfileGeometry(preset.prefsPatch).slice(0, 3).join(" · ")}
          </span>
        </button>
        {#if activeTab}
          <button
            type="button"
            class="gp-icon-btn shrink-0 {isPinned ? 'text-accent' : 'text-textMuted'}"
            data-testid="layout-pin-preset-{preset.id}"
            title={isPinned
              ? `Unpin ${preset.name} from ${activeTab.label}`
              : `Pin ${preset.name} to ${activeTab.label}`}
            aria-label={isPinned
              ? `Unpin ${preset.name} from ${activeTab.label}`
              : `Pin ${preset.name} to ${activeTab.label}`}
            aria-pressed={isPinned}
            onclick={() => togglePinProfile(preset.id)}
          >
            <Pin size={12} aria-hidden="true" />
          </button>
        {/if}
      </div>
    {/each}
  </div>

  {#if $interfaceStore.savedProfiles.length > 0}
    <div class="gp-menu-sep" role="separator"></div>
    <div class="px-1.5 pt-0.5 gp-label">
      Saved profiles
    </div>
    <div class="flex flex-col gap-0.5 max-h-44 overflow-y-auto">
      {#each $interfaceStore.savedProfiles as profile (profile.id)}
        {@const isCurrent = effectiveProfileId === profile.id}
        {@const isPinned = pinnedProfileId === profile.id}
        {@const summary = savedProfileSummary(profile.payload, profile.name)}
        <div class="flex items-center gap-1">
          <button
            type="button"
            class="gp-menu-item flex-1 min-w-0 flex-col! items-stretch! gap-0.5 py-1.5! {isCurrent
              ? 'bg-accent/12'
              : ''}"
            data-testid="layout-saved-{profile.id}"
            disabled={busy}
            onclick={() => void selectProfile(profile.id)}
          >
            <span class="flex items-center justify-between gap-1.5 w-full">
              <span class="font-medium truncate">{profile.name}</span>
              {#if isCurrent}
                <Check size={12} class="text-accent shrink-0" aria-hidden="true" />
              {/if}
            </span>
            {#if summary}
              <span class="text-micro text-textMuted truncate">{summary}</span>
            {/if}
          </button>
          {#if activeTab}
            <button
              type="button"
              class="gp-icon-btn shrink-0 {isPinned ? 'text-accent' : 'text-textMuted'}"
              data-testid="layout-pin-saved-{profile.id}"
              title={isPinned
                ? `Unpin ${profile.name} from ${activeTab.label}`
                : `Pin ${profile.name} to ${activeTab.label}`}
              aria-label={isPinned
                ? `Unpin ${profile.name} from ${activeTab.label}`
                : `Pin ${profile.name} to ${activeTab.label}`}
              aria-pressed={isPinned}
              onclick={() => togglePinProfile(profile.id)}
            >
              <Pin size={12} aria-hidden="true" />
            </button>
          {/if}
        </div>
      {/each}
    </div>
  {/if}

  {#if statusNote}
    <div class="px-1.5 text-micro text-ok">{statusNote}</div>
  {/if}
  {#if errorNote}
    <div class="px-1.5 text-micro text-danger">{errorNote}</div>
  {/if}

  <div class="gp-menu-sep" role="separator"></div>

  <button
    type="button"
    class="gp-menu-item justify-between! py-1! text-textMuted"
    data-testid="layout-manage-profiles"
    onclick={openProfilesSettings}
  >
    <span class="flex items-center gap-1.5">
      <SlidersHorizontal size={12} aria-hidden="true" />
      <span>Manage Profiles in Settings…</span>
    </span>
    <Settings size={11} aria-hidden="true" />
  </button>
</div>
