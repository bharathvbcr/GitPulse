/**
 * Closed palette for repository tabs and tab groups.
 *
 * Names, not CSS. A saved workspace is untrusted input, and a free-form color
 * would be an injection into style attributes. Anything outside this list is
 * refused. Group colors are stored as an array of pairs, never as an object
 * keyed by the group name, so a group called `__proto__` cannot assign a
 * prototype.
 */

export const TAB_COLORS = [
  "red",
  "orange",
  "amber",
  "green",
  "teal",
  "blue",
  "violet",
  "pink",
] as const;

export type TabColor = (typeof TAB_COLORS)[number];

const TAB_COLOR_IDS: ReadonlySet<string> = new Set(TAB_COLORS);

export const TAB_COLOR_LABEL: Record<TabColor, string> = {
  red: "Red",
  orange: "Orange",
  amber: "Amber",
  green: "Green",
  teal: "Teal",
  blue: "Blue",
  violet: "Violet",
  pink: "Pink",
};

/** Solid ink for marks and swatches. Every entry meets >= 4.5:1 contrast against white ink. */
export const TAB_COLOR_INK: Record<TabColor, string> = {
  red: "#e11d48",
  orange: "#c2410c",
  amber: "#b45309",
  green: "#047857",
  teal: "#0f766e",
  blue: "#2563eb",
  violet: "#7c3aed",
  pink: "#be185d",
};

/** High-contrast ink for badges under `data-contrast="more"` / `prefers-contrast: more` (>= 7:1 vs white). */
export const TAB_COLOR_INK_HIGH_CONTRAST: Record<TabColor, string> = {
  red: "#9f1239",
  orange: "#9a3412",
  amber: "#92400e",
  green: "#065f46",
  teal: "#115e59",
  blue: "#1e40af",
  violet: "#5b21b6",
  pink: "#9d174d",
};

/**
 * Accessible foreground ink paired with each `TAB_COLOR_INK` fill (and its
 * `TAB_COLOR_INK_HIGH_CONTRAST` counterpart). Every `TAB_COLOR_INK` swatch is
 * dark enough for white ink (4.70:1 to 6.04:1; 7.09:1 and up in high
 * contrast), and near-black would fall below AA on the darkened swatches, so
 * every monogram badge uses `#ffffff` to clear WCAG 2.2 AA.
 */
export const TAB_COLOR_ON_INK: Record<TabColor, string> = {
  red: "#ffffff",
  orange: "#ffffff",
  amber: "#ffffff",
  green: "#ffffff",
  teal: "#ffffff",
  blue: "#ffffff",
  violet: "#ffffff",
  pink: "#ffffff",
};

/** Lighter ink for icons and text painted directly over dark tab surfaces (>= 4.5:1 on dark surfaces). */
export const TAB_COLOR_DARK_INK: Record<TabColor, string> = {
  red: "#fb7185",
  orange: "#fb923c",
  amber: "#fbbf24",
  green: "#34d399",
  teal: "#2dd4bf",
  blue: "#60a5fa",
  violet: "#a78bfa",
  pink: "#f472b6",
};

export interface GroupColor {
  readonly group: string;
  readonly color: TabColor;
}

export function normalizeTabColor(raw: unknown): TabColor | null {
  if (typeof raw !== "string") return null;
  const id = raw.normalize("NFC").trim().toLowerCase();
  return TAB_COLOR_IDS.has(id) ? (id as TabColor) : null;
}

/**
 * `group` must already be a normalized group name. Comparison is exact so a
 * caller that forgot to normalize does not silently miss.
 */
export function lookupGroupColor(
  colors: readonly GroupColor[] | null | undefined,
  group: string | null | undefined,
): TabColor | null {
  if (!group || !colors) return null;
  for (const entry of colors) {
    if (entry?.group === group) return normalizeTabColor(entry.color);
  }
  return null;
}
