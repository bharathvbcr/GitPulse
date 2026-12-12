/**
 * Built-in theme presets: the gallery at the top of Settings -> Appearance.
 *
 * A preset is a `gitpulse-theme/1` theme (so it goes through the same
 * validator, the same contrast guard and the same derivation as an imported
 * file; a preset is not a second palette path) plus the window-level choices a
 * theme file cannot carry: a wallpaper and a material intensity. Applying one is
 * a single preference patch built by `presetPatch`.
 *
 * `presets.contract.test.ts` derives its cases from this list: every preset
 * must validate, derive without a refusal, and have a material floor the
 * slider can reach. Adding a preset adds its checks.
 */
import { DEFAULT_ACCENT } from "../accents";
import { SHIPPED_CONTRAST, deriveTokens, type Appearance } from "../color/derive";
import type { BackdropId } from "./backdrops";
import { THEME_SCHEMA_ID, validateTheme, type GitPulseTheme } from "./themeSchema";
import { APPEARANCE_DEFAULTS, type AppearancePrefs } from "./apply";
import { themeToPatch } from "./themeFile";

export type PresetCategory = "seasonal" | "festive" | "developer" | "sci-fi" | "brand";

export const PRESET_CATEGORIES: readonly { readonly id: "all" | PresetCategory; readonly label: string }[] = [
  { id: "all", label: "All" },
  { id: "seasonal", label: "Seasonal" },
  { id: "festive", label: "Festive" },
  { id: "developer", label: "Developer" },
  { id: "sci-fi", label: "Sci-Fi" },
  { id: "brand", label: "Brand" },
];

export interface ThemePreset {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly category: PresetCategory;
  /** Validated at module load; the validator's output, never the literal. */
  readonly theme: GitPulseTheme;
  readonly backdrop: BackdropId;
  /**
   * Material intensity for the preset's appearance, 0..1. A wallpaper preset
   * uses 0 (the measured floor still applies) so the picture shows through;
   * Pure Black uses 1 so nothing does.
   */
  readonly material: number;
}

type PresetSource = Omit<ThemePreset, "theme"> & { readonly theme: Omit<GitPulseTheme, "schema"> };

const SOURCES: readonly PresetSource[] = [
  {
    id: "cobalt",
    label: "Waylode Cobalt",
    description: "Deep midnight slate with a sky-cobalt accent.",
    category: "brand",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Waylode Cobalt",
      appearance: "dark",
      colors: { base: "#060a14", accent: "#38bdf8", contrast: 0.55 },
      field: { hues: ["#0c4a6e", "#1d4ed8", "#1e3a8a", "#0369a1"], gain: 0.65 },
    },
  },
  {
    id: "lodestar",
    label: "Waylode Lodestar",
    description: "Midnight navy with a lodestar teal accent and warm amber field.",
    category: "brand",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Waylode Lodestar",
      appearance: "dark",
      colors: { base: "#0a0d14", accent: "#2dd4bf", contrast: 0.55 },
      field: { hues: ["#0f766e", "#b45309", "#0369a1", "#115e59"], gain: 0.65 },
    },
  },
  {
    id: "oxblood",
    label: "VBCR Oxblood",
    description: "Deep oxblood obsidian with a crimson accent.",
    category: "brand",
    backdrop: "none",
    material: 0,
    theme: {
      name: "VBCR Oxblood",
      appearance: "dark",
      colors: { base: "#0c0608", accent: "#ef4444", contrast: 0.55 },
      field: { hues: ["#7f1d1d", "#991b1b", "#450a0a", "#630e0e"], gain: 0.6 },
    },
  },
  {
    id: "gilded",
    label: "Waylode Gilded",
    description: "Dark bronze surfaces with a gilded gold accent.",
    category: "brand",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Waylode Gilded",
      appearance: "dark",
      colors: { base: "#0c0905", accent: "#fbbf24", contrast: 0.55 },
      field: { hues: ["#78350f", "#92400e", "#451a03", "#b45309"], gain: 0.6 },
    },
  },
  // Seasonal & light-mode looks.
  {
    id: "spring-linen",
    label: "Spring Linen",
    description: "Warm paper-linen light surfaces with a clear sky-teal accent and woven linen geometry.",
    category: "seasonal",
    backdrop: "linen-grid",
    material: 0,
    theme: {
      name: "Spring Linen",
      appearance: "light",
      colors: { base: "#f6f3ec", accent: "#0b6e8a", contrast: 0.5 },
      field: { hues: ["#cbe4f2", "#dcebe6", "#e6dfd1", "#d4e7f5"], gain: 0.45 },
    },
  },
  {
    id: "botanical-wash",
    label: "Botanical Wash",
    description: "Soft spring ivory with a botanical sage-green accent and gentle foliage wash.",
    category: "seasonal",
    backdrop: "spring-botanical",
    material: 0,
    theme: {
      name: "Botanical Wash",
      appearance: "light",
      colors: { base: "#f3f7f2", accent: "#1b6e42", contrast: 0.5 },
      field: { hues: ["#cfe8d6", "#dcefe5", "#f0e1dc", "#d7ebd2"], gain: 0.45 },
    },
  },
  {
    id: "summer-horizon",
    label: "Summer Horizon",
    description: "Sunlit coastal sand with a warm amber-terracotta accent over a horizon wash.",
    category: "seasonal",
    backdrop: "summer-horizon",
    material: 0,
    theme: {
      name: "Summer Horizon",
      appearance: "light",
      colors: { base: "#faf5eb", accent: "#a84c08", contrast: 0.5 },
      field: { hues: ["#f5d7a8", "#e8eef5", "#f0cc9c", "#f3e2c4"], gain: 0.45 },
    },
  },
  {
    id: "autumn-canopy",
    label: "Autumn Canopy",
    description: "Roasted twilight umber with an ember-amber accent and layered autumn foliage.",
    category: "seasonal",
    backdrop: "autumn-canopy",
    material: 0,
    theme: {
      name: "Autumn Canopy",
      appearance: "dark",
      colors: { base: "#120b07", accent: "#f59e0b", contrast: 0.55 },
      field: { hues: ["#92400e", "#7c2d12", "#b45309", "#5c1f0a"], gain: 0.65 },
    },
  },
  {
    id: "winter-frost",
    label: "Winter Frost",
    description: "Crisp glacial navy with an ice-sky accent and faceted frost lattice.",
    category: "seasonal",
    backdrop: "winter-frost",
    material: 0,
    theme: {
      name: "Winter Frost",
      appearance: "dark",
      colors: { base: "#070e17", accent: "#7dd3fc", contrast: 0.55 },
      field: { hues: ["#0c4a6e", "#1e3a5f", "#0e3a54", "#1d4ed8"], gain: 0.6 },
    },
  },
  // Festive looks.
  {
    id: "solstice-glow",
    label: "Solstice Glow",
    description: "Evening plum-slate with a golden lantern accent and warm festive bokeh.",
    category: "festive",
    backdrop: "festive-lantern",
    material: 0,
    theme: {
      name: "Solstice Glow",
      appearance: "dark",
      colors: { base: "#120910", accent: "#fbbf24", contrast: 0.55 },
      field: { hues: ["#9a3412", "#881337", "#b45309", "#581c45"], gain: 0.65 },
    },
  },
  {
    id: "neural-hud",
    label: "Neural HUD",
    description: "Deep navy with a cyan heads-up display and a node-graph wallpaper.",
    category: "sci-fi",
    backdrop: "neural",
    material: 0,
    theme: {
      name: "Neural HUD",
      appearance: "dark",
      colors: { base: "#06101c", accent: "#4cc9ff", contrast: 0.55 },
      field: { hues: ["#0b5f8a", "#0e8fa3", "#1d3f9e", "#0a6d7a"], gain: 0.8 },
    },
  },
  {
    id: "reactor",
    label: "Reactor",
    description: "A glowing ringed core on dark red and gold, with a cyan accent.",
    category: "sci-fi",
    backdrop: "reactor",
    material: 0,
    theme: {
      name: "Reactor",
      appearance: "dark",
      colors: { base: "#0d0809", accent: "#5fe1ff", contrast: 0.55 },
      field: { hues: ["#8a1a1a", "#a8741c", "#127a99", "#6b1020"], gain: 0.7 },
    },
  },
  {
    id: "pure-black",
    label: "Pure Black",
    description: "True black surfaces and a neutral accent. No glow, no wallpaper.",
    category: "developer",
    backdrop: "none",
    material: 1,
    theme: {
      name: "Pure Black",
      appearance: "dark",
      colors: { base: "#000000", accent: "#d4d4d8", contrast: 0.5 },
      field: { hues: ["#000000", "#000000", "#000000", "#000000"], gain: 0 },
    },
  },
  {
    id: "crimson",
    label: "Crimson",
    description: "Black with a red accent and red hex plating.",
    category: "sci-fi",
    backdrop: "hex",
    material: 0,
    theme: {
      name: "Crimson",
      appearance: "dark",
      colors: { base: "#080505", accent: "#ff4d4d", contrast: 0.5 },
      field: { hues: ["#7a0d0d", "#4a0808", "#9a1515", "#3a0606"], gain: 0.6 },
    },
  },
  {
    id: "phosphor",
    label: "Phosphor",
    description: "A green-on-black terminal look with circuit traces.",
    category: "developer",
    backdrop: "circuit",
    material: 0,
    theme: {
      name: "Phosphor",
      appearance: "dark",
      colors: { base: "#030b06", accent: "#3dff8a", contrast: 0.5 },
      field: { hues: ["#0b5a2a", "#0a3d1f", "#127a3a", "#06301a"], gain: 0.6 },
    },
  },
  {
    id: "synthwave",
    label: "Synthwave",
    description: "Purple dusk with a magenta accent and a retro horizon.",
    category: "sci-fi",
    backdrop: "horizon",
    material: 0,
    theme: {
      name: "Synthwave",
      appearance: "dark",
      colors: { base: "#120a1f", accent: "#ff5fd2", contrast: 0.5 },
      field: { hues: ["#6a1b9a", "#b0207a", "#3a1e8a", "#c2410c"], gain: 0.8 },
    },
  },
  // Developer looks.
  {
    id: "amber-crt",
    label: "Amber CRT",
    description: "An amber phosphor terminal with scanlines and a git log on the glass.",
    category: "developer",
    backdrop: "scanlines",
    material: 0,
    theme: {
      name: "Amber CRT",
      appearance: "dark",
      colors: { base: "#0c0700", accent: "#ffb000", contrast: 0.5 },
      field: { hues: ["#6b3f00", "#8a5200", "#4a2a00", "#a86400"], gain: 0.6 },
    },
  },
  {
    id: "blueprint",
    label: "Blueprint",
    description: "Drafting blue with a pale cyan accent over a technical drawing.",
    category: "developer",
    backdrop: "blueprint",
    material: 0,
    theme: {
      name: "Blueprint",
      appearance: "dark",
      colors: { base: "#071a33", accent: "#8fd0ff", contrast: 0.55 },
      field: { hues: ["#0b3d7a", "#12528f", "#0a2f5e", "#1a6aa8"], gain: 0.6 },
    },
  },
  {
    id: "midnight-ide",
    label: "Midnight IDE",
    description: "A soft charcoal editor with a lavender accent and pink highlights.",
    category: "developer",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Midnight IDE",
      appearance: "dark",
      colors: { base: "#1c1d26", accent: "#b38cff", contrast: 0.5 },
      field: { hues: ["#5b3e9e", "#9c3f80", "#2f4a8a", "#3e8a6b"], gain: 0.6 },
    },
  },
  {
    id: "arctic",
    label: "Arctic",
    description: "Cool slate greys with a frost-blue accent.",
    category: "developer",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Arctic",
      appearance: "dark",
      colors: { base: "#232a36", accent: "#7fc8d8", contrast: 0.5 },
      field: { hues: ["#3b5a7a", "#4f7a8f", "#2e4560", "#5f6f8f"], gain: 0.5 },
    },
  },
  {
    id: "solar-dark",
    label: "Solar Dark",
    description: "Deep teal surfaces with a warm yellow accent, easy on long sessions.",
    category: "developer",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Solar Dark",
      appearance: "dark",
      colors: { base: "#04262e", accent: "#e0a500", contrast: 0.5 },
      field: { hues: ["#0d5560", "#7a5a0a", "#124a6a", "#5a6a10"], gain: 0.5 },
    },
  },
  {
    id: "daylight",
    label: "Daylight",
    description: "A crisp white editor look with a clear blue accent.",
    category: "developer",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Daylight",
      appearance: "light",
      colors: { base: "#fafbfc", accent: "#0a63c9", contrast: 0.5 },
      field: { hues: ["#c9dcf5", "#d8e6f7", "#c4d4ec", "#e0ebf8"], gain: 0.5 },
    },
  },
  // Science-fiction looks.
  {
    id: "nebula",
    label: "Nebula",
    description: "Violet and teal gas clouds in a starfield, with a lilac accent.",
    category: "sci-fi",
    backdrop: "nebula",
    material: 0,
    theme: {
      name: "Nebula",
      appearance: "dark",
      colors: { base: "#07050f", accent: "#c09cff", contrast: 0.55 },
      field: { hues: ["#5a1fa8", "#137f86", "#8a2a6a", "#2a2f9e"], gain: 0.8 },
    },
  },
  {
    id: "orbital",
    label: "Orbital",
    description: "A ringed planet and orbit tracks on black, with an apricot accent.",
    category: "sci-fi",
    backdrop: "orbit",
    material: 0,
    theme: {
      name: "Orbital",
      appearance: "dark",
      colors: { base: "#05070d", accent: "#ffb36b", contrast: 0.55 },
      field: { hues: ["#8a4a1e", "#1e3a6a", "#a8642a", "#2a2f4a"], gain: 0.6 },
    },
  },
  {
    id: "neon-city",
    label: "Neon City",
    description: "A night skyline in magenta and cyan, with a cyan accent.",
    category: "sci-fi",
    backdrop: "skyline",
    material: 0,
    theme: {
      name: "Neon City",
      appearance: "dark",
      colors: { base: "#0d0518", accent: "#36e3ff", contrast: 0.55 },
      field: { hues: ["#8a1a7a", "#13708a", "#4a1a8a", "#a8205a"], gain: 0.8 },
    },
  },
  {
    id: "hyperspace",
    label: "Hyperspace",
    description: "Star streaks rushing toward a bright core, with an ice-blue accent.",
    category: "sci-fi",
    backdrop: "warp",
    material: 0,
    theme: {
      name: "Hyperspace",
      appearance: "dark",
      colors: { base: "#02030a", accent: "#8fb8ff", contrast: 0.55 },
      field: { hues: ["#1a2f8a", "#2a5aa8", "#101a5a", "#3a4ab0"], gain: 0.7 },
    },
  },
  {
    id: "paper",
    label: "Paper",
    description: "A warm light theme with a rust accent.",
    category: "developer",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Paper",
      appearance: "light",
      colors: { base: "#f6f1e7", accent: "#b4410f", contrast: 0.5 },
      field: { hues: ["#f2c48d", "#e8a87c", "#d9b38c", "#f0d5a8"], gain: 0.5 },
    },
  },
];

function build(source: PresetSource): ThemePreset {
  const checked = validateTheme({ ...source.theme, schema: THEME_SCHEMA_ID });
  if (!checked.ok) {
    // A shipped preset that fails the shipped validator is a build defect; say
    // which one loudly instead of shipping a gallery card that does nothing.
    const detail = checked.errors.map((error) => `${error.path} ${error.message}`).join("; ");
    throw new Error(`theme preset "${source.id}" is invalid: ${detail}`);
  }
  return { ...source, theme: checked.theme };
}

export const THEME_PRESETS: readonly ThemePreset[] = SOURCES.map(build);

export function presetById(id: string): ThemePreset | undefined {
  return THEME_PRESETS.find((preset) => preset.id === id);
}

/**
 * The preference patch that puts `theme` in force from the gallery: the theme,
 * with the accent reset so the theme's own accent draws (a leftover preset or
 * custom accent would override it in `planAppearance`).
 */
export function themeSelectionPatch(
  theme: GitPulseTheme,
  current?: Pick<AppearancePrefs, "customThemeByAppearance">,
): Partial<AppearancePrefs> {
  return {
    customTheme: theme,
    customThemeByAppearance: {
      dark: current?.customThemeByAppearance?.dark ?? null,
      light: current?.customThemeByAppearance?.light ?? null,
      [theme.appearance]: theme,
    },
    customAccent: "",
    accent: DEFAULT_ACCENT,
    ...(theme.shape === undefined ? {} : { radiusScale: theme.shape.radiusScale }),
  };
}

/** Everything applying `preset` changes. The caller also switches the window to `preset.theme.appearance`. */
export function presetPatch(
  preset: ThemePreset,
  current: Pick<AppearancePrefs, "materialIntensity" | "customThemeByAppearance" | "backdropByAppearance">,
): Partial<AppearancePrefs> {
  const appearance: Appearance = preset.theme.appearance;
  return {
    ...themeSelectionPatch(preset.theme, current),
    backdrop: preset.backdrop,
    backdropByAppearance: {
      dark: current.backdropByAppearance?.dark ?? null,
      light: current.backdropByAppearance?.light ?? null,
      [appearance]: preset.backdrop,
    },
    materialIntensity: { ...current.materialIntensity, [appearance]: preset.material },
  };
}

type ClearableFields =
  | "customTheme"
  | "customThemeByAppearance"
  | "backdrop"
  | "backdropByAppearance"
  | "materialIntensity"
  | "radiusScale"
  | "fontUi"
  | "fontMono";

export function clearThemePatch(
  current: Pick<AppearancePrefs, ClearableFields>,
  appearanceToClear?: Appearance,
): Partial<AppearancePrefs> {
  const targetAppearance = appearanceToClear ?? current.customTheme?.appearance;
  const theme =
    (targetAppearance ? current.customThemeByAppearance?.[targetAppearance] : null) ??
    current.customTheme;
  if (theme === null) return {};
  const stamped = themeToPatch(theme);
  const keptUnless = <K extends "radiusScale" | "fontUi" | "fontMono">(key: K): Partial<AppearancePrefs> =>
    stamped[key] !== undefined && current[key] === stamped[key] ? { [key]: APPEARANCE_DEFAULTS[key] } : {};
  const preset = THEME_PRESETS.find((candidate) => sameTheme(candidate.theme, theme));
  const appearance: Appearance | null = preset ? preset.theme.appearance : null;
  const nextByApp = {
    dark: current.customThemeByAppearance?.dark ?? null,
    light: current.customThemeByAppearance?.light ?? null,
    [theme.appearance]: null,
  };
  const slotBackdrop = appearance ? (current.backdropByAppearance?.[appearance] ?? null) : null;
  const clearBackdropSlot = preset && appearance && slotBackdrop === preset.backdrop;
  return {
    customTheme: current.customTheme && sameTheme(current.customTheme, theme) ? null : current.customTheme,
    customThemeByAppearance: nextByApp,
    ...keptUnless("radiusScale"),
    ...keptUnless("fontUi"),
    ...keptUnless("fontMono"),
    ...(preset && current.backdrop === preset.backdrop ? { backdrop: APPEARANCE_DEFAULTS.backdrop } : {}),
    ...(clearBackdropSlot
      ? {
          backdropByAppearance: {
            dark: current.backdropByAppearance?.dark ?? null,
            light: current.backdropByAppearance?.light ?? null,
            [appearance]: null,
          },
        }
      : {}),
    ...(preset && appearance && current.materialIntensity[appearance] === preset.material
      ? {
          materialIntensity: {
            ...current.materialIntensity,
            [appearance]: APPEARANCE_DEFAULTS.materialIntensity[appearance],
          },
        }
      : {}),
  };
}

export interface ThemePreview {
  readonly bg: string;
  readonly surface: string;
  readonly border: string;
  readonly text: string;
  readonly textMuted: string;
  readonly accent: string;
}

const previews = new WeakMap<GitPulseTheme, ThemePreview>();

/**
 * The colours a gallery tile draws, as CSS `rgb()` values: the theme's derived
 * palette after the contrast guard, i.e. what the window would actually paint,
 * not the raw hex the file asked for. Falls back to the requested base and
 * accent when the derivation refuses (the tile still says what the file is).
 */
export function themePreview(theme: GitPulseTheme): ThemePreview {
  const known = previews.get(theme);
  if (known) return known;
  const result = deriveTokens(
    { base: theme.colors.base, accent: theme.colors.accent, contrast: theme.colors.contrast ?? SHIPPED_CONTRAST },
    theme.appearance,
  );
  const rgb = (triplet: string) => `rgb(${triplet})`;
  const preview: ThemePreview = result.ok
    ? {
        bg: rgb(result.tokens["--c-bg"]),
        surface: rgb(result.tokens["--c-surface"]),
        border: rgb(result.tokens["--c-border"]),
        text: rgb(result.tokens["--c-text"]),
        textMuted: rgb(result.tokens["--c-text-muted"]),
        accent: rgb(result.tokens["--c-accent"]),
      }
    : {
        bg: theme.colors.base,
        surface: theme.colors.base,
        border: theme.colors.accent,
        text: theme.colors.accent,
        textMuted: theme.colors.accent,
        accent: theme.colors.accent,
      };
  previews.set(theme, preview);
  return preview;
}

/** Same theme, by value: the validator's output is key-ordered, so its JSON is canonical. */
export function sameTheme(a: GitPulseTheme | null, b: GitPulseTheme | null): boolean {
  if (a === null || b === null) return a === b;
  return JSON.stringify(a) === JSON.stringify(b);
}
