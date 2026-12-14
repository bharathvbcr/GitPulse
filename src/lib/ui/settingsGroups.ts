import { SETTINGS_CATALOG, type SettingEntry } from "./settingsCatalog";
import type { SettingsSectionId } from "./settingsSections";

/**
 * The groups each Settings page is laid out in, derived directly from the
 * declarative `SETTINGS_CATALOG` schema in catalog order.
 */
export interface SettingsGroup {
  readonly section: SettingsSectionId;
  /** The pill's text, and the group's line in the rail tooltip. */
  readonly label: string;
  /** Catalog ids, in page order. */
  readonly settings: readonly string[];
}

export interface VisibleGroup {
  readonly label: string;
  readonly settings: readonly SettingEntry[];
  readonly firstId: string;
}

function buildSettingsGroups(catalog: readonly SettingEntry[]): readonly SettingsGroup[] {
  const groups: Array<{ section: SettingsSectionId; label: string; settings: string[] }> = [];
  const byKey = new Map<string, { section: SettingsSectionId; label: string; settings: string[] }>();

  for (const entry of catalog) {
    const mapKey = `${entry.section}::${entry.group}`;
    let group = byKey.get(mapKey);
    if (!group) {
      group = { section: entry.section, label: entry.group, settings: [] };
      byKey.set(mapKey, group);
      groups.push(group);
    }
    group.settings.push(entry.id);
  }

  return groups;
}

export const SETTINGS_GROUPS: readonly SettingsGroup[] = buildSettingsGroups(SETTINGS_CATALOG);

const CATALOG_BY_ID = new Map<string, SettingEntry>(
  SETTINGS_CATALOG.map((entry) => [entry.id, entry]),
);

/**
 * Visible groups for one section given a row visibility predicate `shown`.
 * Drops groups where every row is hidden by search or host capabilities.
 */
export function visibleGroups(
  section: SettingsSectionId,
  shown: (id: string) => boolean,
): VisibleGroup[] {
  const out: VisibleGroup[] = [];
  for (const group of SETTINGS_GROUPS) {
    if (group.section !== section) continue;
    const settings = group.settings
      .filter(shown)
      .map((id) => CATALOG_BY_ID.get(id))
      .filter((entry): entry is SettingEntry => entry !== undefined);
    if (settings.length === 0) continue;
    out.push({
      label: group.label,
      settings,
      firstId: settings[0].id,
    });
  }
  return out;
}

/**
 * Hover tooltip for a single group pill, listing the visible setting labels it holds.
 */
export function groupTooltip(group: VisibleGroup): string {
  if (group.settings.length === 1) {
    return group.settings[0].label;
  }
  return `${group.label}\n${group.settings.map((entry) => `• ${entry.label}`).join("\n")}`;
}

/**
 * Hover tooltip for a rail section tab, listing its visible group names and settings.
 */
export function sectionTooltip(sectionLabel: string, groups: readonly VisibleGroup[]): string {
  if (groups.length === 0) return sectionLabel;
  const lines = groups.map((group) =>
    group.settings.length === 1
      ? group.settings[0].label
      : `${group.label}: ${group.settings.map((entry) => entry.label).join(", ")}`,
  );
  return `${sectionLabel}\n${lines.join("\n")}`;
}

/** Look up a catalog entry by id (used by tests and tooltips). */
export function catalogEntry(id: string): SettingEntry | undefined {
  return CATALOG_BY_ID.get(id);
}
