import type { HostOS } from "../platform";
import { isViewTab, type ViewTab } from "../repos/persist";
import { activeSectionFor, VIEW_REGISTRY, sectionsFor } from "./viewRegistry";
import { sectionChord, viewAccelerator } from "./viewShortcuts";
import { visibleSectionsFor } from "./viewVisibility";

/**
 * Glanceable destination cards for the header and section bars.
 *
 * Copy lives on the view registry (one catalog). This module only assembles
 * it with the shortcut table and the chip list the tooltip paints, so a
 * renamed section cannot leave the card advertising a pane that is gone.
 */

export interface GuideChip {
  readonly id: string;
  readonly label: string;
  readonly active: boolean;
}

export interface DestinationGuide {
  readonly key: string;
  readonly view: ViewTab;
  readonly section: string | null;
  readonly title: string;
  readonly subtitle?: string;
  readonly summary: string;
  readonly shortcut: string | null;
  readonly chips: readonly GuideChip[];
}

/** Attribute value written on a view or section tab. */
export function tipGuideKey(view: ViewTab, section?: string | null): string {
  return section ? `${view}:${section}` : view;
}

/** Stable id for the visually-hidden description a tab points at. */
export function tipGuideDescId(key: string): string {
  return `gitpulse-view-guide-${key.replace(/[^a-z0-9-]+/gi, "-")}`;
}

export function parseTipGuideKey(
  key: string,
): { view: ViewTab; section: string | null } | null {
  const trimmed = key.trim();
  if (!trimmed) return null;
  const colon = trimmed.indexOf(":");
  if (colon === -1) {
    return isViewTab(trimmed) ? { view: trimmed, section: null } : null;
  }
  const view = trimmed.slice(0, colon);
  const section = trimmed.slice(colon + 1);
  if (!isViewTab(view) || section.length === 0) return null;
  return { view, section };
}

/** What the app looks like right now, so a card matches the header it is on. */
export interface GuideContext {
  /** The open view. Unknown means no section chord is printed. */
  readonly activeView?: ViewTab | null;
  /** Settings → Features ids that are off. */
  readonly disabled?: readonly string[];
  /** Settings → Views hidden sections (`"<view>:<section>"`). */
  readonly hiddenSections?: readonly string[];
  /** The section each view was last left on. */
  readonly viewSections?: Readonly<Record<string, string>>;
  /** Files still carrying conflict markers (pins Work → Overview). */
  readonly conflictedCount?: number;
}

/**
 * The card for a `data-tip-guide` key, or null when the key names nothing
 * this build still offers.
 *
 * A section's ⌥ digit selects that position in whichever view is open, so it
 * is on the card only when `context.activeView` is the section's own view. The
 * header flyout shows the sections of views that are not open, where the digit
 * would land on the open view's section instead. The digit is counted the way
 * the key handler counts it (`sectionChord`), and the chips are the sections
 * the header lists, plus the card's own.
 */
export function destinationGuide(
  key: string,
  os: HostOS = "macos",
  context: GuideContext = {},
): DestinationGuide | null {
  const parsed = parseTipGuideKey(key);
  if (!parsed) return null;
  const { view, section } = parsed;
  const registration = VIEW_REGISTRY[view];
  const disabled = context.disabled ?? [];
  const listed = new Set(
    visibleSectionsFor(
      view,
      context.hiddenSections ?? [],
      {
        activeSection: activeSectionFor(view, context.viewSections ?? {}),
        conflictedCount: context.conflictedCount ?? 0,
      },
      disabled,
    ).map((entry) => entry.id),
  );
  const sections = sectionsFor(view);
  const mapped = sections.filter((entry) => listed.has(entry.id) || entry.id === section);
  if (!section) {
    return {
      key,
      view,
      section: null,
      title: registration.label,
      ...(registration.subtitle ? { subtitle: registration.subtitle } : {}),
      summary: registration.summary,
      shortcut: viewAccelerator(view, os),
      chips: mapped.map((entry) => ({
        id: entry.id,
        label: entry.label,
        active: false,
      })),
    };
  }
  const found = sections.find((entry) => entry.id === section);
  if (!found) return null;
  return {
    key,
    view,
    section,
    title: found.label,
    summary: found.summary,
    shortcut: context.activeView === view ? sectionChord(view, section, disabled) : null,
    chips: mapped.map((entry) => ({
      id: entry.id,
      label: entry.label,
      active: entry.id === section,
    })),
  };
}
