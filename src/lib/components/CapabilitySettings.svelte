<script lang="ts">
  import { Lock, RotateCcw } from "@lucide/svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import {
    CAPABILITY_REGISTRY,
    capabilitySettingId,
    type CapabilityDefinition,
    type CapabilityKind,
    type CapabilityState,
  } from "../capabilities/registry";
  import {
    capabilityStateOf,
    capabilityStore,
  } from "../capabilities/capabilityStore";
  import { PINNED_SURFACES } from "../features/catalog";
  import { CAPABILITY_GROUP_ORDER } from "../ui/settingsGroups";

  let { shown }: { shown: (id: string) => boolean } = $props();

  const GROUP_COPY: Record<CapabilityKind, { title: string; blurb: string }> = {
    view: {
      title: "Views",
      blurb:
        "Choose whether each view is Enabled (in the header), Hidden (removed from the header, still reachable via command palette and shortcuts), or Disabled (closed across every door). Work stays enabled because the conflict editor lives there.",
    },
    section: {
      title: "Sections",
      blurb:
        "Hide a section from its view's section bar or disable it completely. Each view's landing section stays enabled so an open view always has a pane.",
    },
    surface: {
      title: "Global surfaces",
      blurb:
        "Control Fleet, Agents, and Tasks in the header or turn them off across every door, palette, menu, and shortcut.",
    },
    widget: {
      title: "Status bar & chrome",
      blurb:
        "UI-only controls. Hiding an indicator removes only what is drawn — terminal sessions, Manvi policy checks, and host-load protections keep running underneath.",
    },
    background: {
      title: "Background workers",
      blurb:
        "Work Waylode runs on its own in the Rust backend. Disabling one stops the worker directly.",
    },
  };

  const STATE_META: Record<CapabilityState, { label: string; title: string }> = {
    enabled: { label: "Enabled", title: "Active and visible in navigation and chrome" },
    hidden: {
      label: "Hidden",
      title: "Omitted from chrome; still reachable via palette/shortcuts and protections stay active",
    },
    disabled: {
      label: "Disabled",
      title: "Turned off across UI doors, shortcuts, menus, and attached background workers",
    },
  };

  const GROUPS = CAPABILITY_GROUP_ORDER.map(({ kind, label }) => ({
    kind,
    label,
    entries: CAPABILITY_REGISTRY.filter((cap) => cap.kind === kind),
  }));

  const caps = $derived($capabilityStore);
  const overrideCount = $derived(Object.keys(caps.states).length);
  let saving = $state(false);

  function optionsFor(cap: CapabilityDefinition) {
    return cap.allowedStates.map((state) => ({
      value: state,
      label: STATE_META[state].label,
      title: STATE_META[state].title,
    }));
  }

  async function setState(cap: CapabilityDefinition, next: CapabilityState) {
    if (saving || cap.pinned) return;
    saving = true;
    try {
      await capabilityStore.setState(cap.id, next);
    } finally {
      saving = false;
    }
  }

  async function resetCapabilities() {
    if (saving) return;
    saving = true;
    try {
      await capabilityStore.resetAll();
    } finally {
      saving = false;
    }
  }
</script>

{#if caps.unreadable}
  <section class="gp-card p-4 flex flex-col gap-2" role="alert">
    <p class="text-micro text-warning">
      The capabilities block in tools.json couldn't be read, so everything is enabled and changes are
      refused until it is fixed or removed.{caps.error ? ` ${caps.error}` : ""}
    </p>
  </section>
{:else if caps.error}
  <section class="gp-card p-4 flex flex-col gap-2" role="alert">
    <p class="text-micro text-warning">{caps.error}</p>
    {#if !caps.loaded}
      <button
        type="button"
        class="gp-btn self-start"
        data-variant="secondary"
        data-size="sm"
        onclick={() => void capabilityStore.load()}
      >
        Read capability settings again
      </button>
    {/if}
  </section>
{/if}

{#each GROUPS as group (group.kind)}
  {@const settingIds = group.entries.map((cap) => capabilitySettingId(cap.id))}
  <section
    class="gp-card p-4 flex flex-col gap-3"
    data-capability-group={group.kind}
    hidden={!settingIds.some(shown)}
  >
    <div class="flex items-start justify-between gap-3">
      <div>
        <h3 class="gp-label">{GROUP_COPY[group.kind].title}</h3>
        <p class="text-textMuted text-micro leading-relaxed mt-1">
          {GROUP_COPY[group.kind].blurb}
        </p>
      </div>
      {#if group.kind === "view" && overrideCount > 0}
        <button
          type="button"
          class="gp-btn shrink-0 flex items-center gap-1"
          data-size="sm"
          disabled={saving || caps.unreadable}
          onclick={() => void resetCapabilities()}
        >
          <RotateCcw size={11} />
          <span>Enable all</span>
        </button>
      {/if}
    </div>

    <div class="flex flex-col divide-y divide-edge/50">
      {#each group.entries as cap (cap.id)}
        {@const settingId = capabilitySettingId(cap.id)}
        {@const current = capabilityStateOf(caps, cap.id)}
        <div
          data-setting={settingId}
          data-capability-id={cap.id}
          data-locked={cap.pinned ? "true" : undefined}
          hidden={!shown(settingId)}
          class="py-2.5 first:pt-1 last:pb-1 flex items-center justify-between gap-4"
        >
          <div class="min-w-0 flex-1">
            <div class="flex items-center gap-1.5 text-textPrimary text-meta font-medium">
              <span>{cap.label}</span>
              {#if cap.pinned}
                <span
                  class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-micro bg-surfaceHover text-textMuted"
                  title={cap.pinnedReason ?? "Always enabled"}
                >
                  <Lock size={10} />
                  Always on
                </span>
              {/if}
            </div>
            <p class="text-textMuted text-micro leading-relaxed mt-0.5">
              {cap.pinned && cap.pinnedReason ? `${cap.summary} ${cap.pinnedReason}` : cap.summary}
            </p>
          </div>

          <div class="shrink-0">
            {#if cap.pinned}
              <SettingSegment
                ariaLabel={`${cap.label} state`}
                options={[{ value: "enabled", label: "Enabled", title: cap.pinnedReason ?? "Always enabled" }]}
                value="enabled"
                onselect={() => {}}
              />
            {:else}
              <SettingSegment
                ariaLabel={`${cap.label} state`}
                options={optionsFor(cap)}
                value={current}
                onselect={(next) => {
                  if (!caps.unreadable && !saving) void setState(cap, next);
                }}
              />
            {/if}
          </div>
        </div>
      {/each}
    </div>

    {#if group.kind === "view"}
      <p class="text-textMuted text-micro">
        {PINNED_SURFACES.join(", ")} can never be turned off.
      </p>
    {/if}
  </section>
{/each}
