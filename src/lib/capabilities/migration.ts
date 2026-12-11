import type { InterfacePrefs } from "../stores/interfaceStore";
import {
  clampCapabilityState,
  isCapabilityState,
  isKnownCapability,
  widgetCapabilityId,
  type CapabilityState,
} from "./registry";
import {
  hideFeatureId,
  sectionFeatureId,
  surfaceFeatureId,
  viewFeatureId,
} from "../features/catalog";

const STATE_RANK: Readonly<Record<CapabilityState, number>> = {
  enabled: 0,
  hidden: 1,
  disabled: 2,
};

/**
 * Merges two states for the same capability with deterministic precedence:
 * `disabled` > `hidden` > `enabled`, then clamps to `allowedStates` & pinning.
 */
export function mergeCapabilityState(
  id: string,
  a: CapabilityState | undefined,
  b: CapabilityState | undefined,
): CapabilityState {
  const left = a ? clampCapabilityState(id, a) : "enabled";
  const right = b ? clampCapabilityState(id, b) : "enabled";
  return STATE_RANK[left] >= STATE_RANK[right] ? left : right;
}

/**
 * Extracts hidden capabilities from legacy `interfaceStore` fields.
 */
export function capabilitiesFromInterfacePrefs(
  prefs: Partial<
    Pick<
      InterfacePrefs,
      | "hiddenViews"
      | "hiddenSections"
      | "hiddenSurfaces"
      | "showLanguageBar"
      | "showHarnessBadges"
      | "statusBarWidgets"
    >
  >,
): Record<string, CapabilityState> {
  const out: Record<string, CapabilityState> = {};
  const markHidden = (id: string) => {
    const clamped = clampCapabilityState(id, "hidden");
    if (clamped !== "enabled") out[id] = clamped;
  };

  for (const view of prefs.hiddenViews ?? []) {
    markHidden(viewFeatureId(view));
  }
  for (const entry of prefs.hiddenSections ?? []) {
    const sep = entry.indexOf(":");
    if (sep > 0) {
      markHidden(sectionFeatureId(entry.slice(0, sep), entry.slice(sep + 1)));
    }
  }
  for (const surface of prefs.hiddenSurfaces ?? []) {
    markHidden(surfaceFeatureId(surface));
  }

  const widgets = prefs.statusBarWidgets;
  if (prefs.showLanguageBar === false || widgets?.language === false) {
    markHidden(widgetCapabilityId("language"));
  }
  if (widgets?.cadence === false) {
    markHidden(widgetCapabilityId("cadence"));
  }
  if (widgets?.palette === false) {
    markHidden(widgetCapabilityId("palette"));
  }
  if (widgets?.shortcuts === false) {
    markHidden(widgetCapabilityId("shortcuts"));
  }
  if (widgets?.host_load === false) {
    markHidden(hideFeatureId("host-load"));
  }
  if (prefs.showHarnessBadges === false || widgets?.manvi === false) {
    markHidden(hideFeatureId("manvi"));
  }

  return out;
}

/**
 * Converts legacy `tools.json` v1 `features.disabled` ids into capability states.
 * UI-only `hide:*` ids map to `"hidden"`, pinned ids clamp to `"enabled"`,
 * and unknown ids are preserved as `"disabled"` so forward-compatible saves
 * never drop them.
 */
export function capabilitiesFromLegacyDisabled(
  disabled: readonly string[],
): Record<string, CapabilityState> {
  const out: Record<string, CapabilityState> = {};
  for (const id of disabled) {
    if (typeof id !== "string" || id.length === 0) continue;
    const state = clampCapabilityState(id, "disabled");
    if (state !== "enabled") {
      out[id] = state;
    }
  }
  return out;
}

/**
 * Merges multiple capability maps with deterministic precedence
 * (`disabled` > `hidden` > `enabled`), omitting `"enabled"` defaults.
 */
export function mergeCapabilityMaps(
  ...maps: ReadonlyArray<Readonly<Record<string, CapabilityState>> | null | undefined>
): Record<string, CapabilityState> {
  const merged: Record<string, CapabilityState> = {};
  for (const map of maps) {
    if (!map) continue;
    for (const [id, state] of Object.entries(map)) {
      if (!isCapabilityState(state)) continue;
      const next = mergeCapabilityState(id, merged[id], state);
      if (next === "enabled") {
        delete merged[id];
      } else {
        merged[id] = next;
      }
    }
  }
  return merged;
}

/**
 * Splits a normalized capability map into known states and unknown states
 * (ids from newer builds that must be preserved verbatim on save).
 */
export function splitKnownAndUnknownCapabilities(
  raw: unknown,
): { known: Record<string, CapabilityState>; unknown: Record<string, CapabilityState> } {
  const known: Record<string, CapabilityState> = {};
  const unknown: Record<string, CapabilityState> = {};
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return { known, unknown };
  }
  for (const [id, value] of Object.entries(raw as Record<string, unknown>)) {
    if (!isCapabilityState(value)) continue;
    const clamped = clampCapabilityState(id, value);
    if (clamped === "enabled") continue;
    if (isKnownCapability(id)) {
      known[id] = clamped;
    } else {
      unknown[id] = clamped;
    }
  }
  return { known, unknown };
}

/**
 * Projects a capability map back into the legacy `disabled` list expected by
 * existing consumers (`featureStore`, `clamp.ts`, `ShortcutsModal`, etc.):
 * - Any capability in `"disabled"` state
 * - Any `hide:*` capability in `"hidden"` state (matching v1 `hide:*` semantics)
 */
export function legacyDisabledFromCapabilities(
  states: Readonly<Record<string, CapabilityState>>,
): string[] {
  const out: string[] = [];
  for (const [id, state] of Object.entries(states)) {
    const clamped = clampCapabilityState(id, state);
    if (clamped === "disabled" || (id.startsWith("hide:") && clamped === "hidden")) {
      out.push(id);
    }
  }
  return out.sort();
}
