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

export const PRESET_CATEGORIES = [
  "seasonal",
  "diurnal",
  "festive",
  "developer",
  "scifi",
  "brand",
] as const;
export type PresetCategory = (typeof PRESET_CATEGORIES)[number];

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
  /** Optional counterpart preset id for paired light/dark diurnal sets. */
  readonly diurnalPairId?: string;
}

type PresetSource = Omit<ThemePreset, "theme"> & { readonly theme: Omit<GitPulseTheme, "schema"> };

const SOURCES: readonly PresetSource[] = [
  // Waylode Brand looks.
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
  // Seasonal atmospheric looks (all four seasons, light & dark).
  {
    id: "spring-blossom",
    label: "Spring Blossom",
    description: "Crisp pastel spring workspace with a rose-sky accent over Morning Orchard.",
    category: "seasonal",
    backdrop: "morning-orchard",
    material: 0,
    theme: {
      name: "Spring Blossom",
      appearance: "light",
      colors: { base: "#fbf7f9", accent: "#b83b6e", contrast: 0.55 },
      field: { hues: ["#f2d2df", "#d9e7f5", "#e2eadc", "#f5dfe8"], gain: 0.5 },
    },
  },
  {
    id: "summer-coast",
    label: "Summer Coast",
    description: "Bright sunlit coastal workspace with a deep ocean-teal accent over Coastal Sun.",
    category: "seasonal",
    backdrop: "coastal-sun",
    material: 0,
    theme: {
      name: "Summer Coast",
      appearance: "light",
      colors: { base: "#f7fbfd", accent: "#0b6e8a", contrast: 0.55 },
      field: { hues: ["#c5e5f2", "#e8eef2", "#cbe3e8", "#f0e6d2"], gain: 0.5 },
    },
  },
  {
    id: "autumn-ember",
    label: "Autumn Ember",
    description: "Moody autumn slate with a warm amber accent over Maple Ridge.",
    category: "seasonal",
    backdrop: "maple-ridge",
    material: 0,
    theme: {
      name: "Autumn Ember",
      appearance: "dark",
      colors: { base: "#120d10", accent: "#f59e42", contrast: 0.55 },
      field: { hues: ["#7c3a1d", "#9a4a24", "#47252d", "#8c3b20"], gain: 0.6 },
    },
  },
  {
    id: "winter-frost",
    label: "Winter Frost",
    description: "Clean alpine winter workspace with a frost-blue accent over Winter Pine.",
    category: "seasonal",
    backdrop: "winter-pine",
    material: 0,
    theme: {
      name: "Winter Frost",
      appearance: "light",
      colors: { base: "#f5f8fc", accent: "#1c5da6", contrast: 0.55 },
      field: { hues: ["#cfe0f2", "#dce9f7", "#c4d7eb", "#e3eef8"], gain: 0.5 },
    },
  },
  // Paired light/dark diurnal sets.
  {
    id: "morning-mist",
    label: "Morning Mist",
    description: "Calm silver-blue daylight theme paired with Alpine Dusk for automatic diurnal transitions.",
    category: "diurnal",
    diurnalPairId: "alpine-dusk",
    backdrop: "morning-mist",
    material: 0,
    theme: {
      name: "Morning Mist",
      appearance: "light",
      colors: { base: "#f4f7fb", accent: "#1d5fa3", contrast: 0.55 },
      field: { hues: ["#cddbe9", "#dce5ef", "#c2d2e3", "#e2eaf2"], gain: 0.5 },
    },
  },
  {
    id: "alpine-dusk",
    label: "Alpine Dusk",
    description: "Twilight indigo evening theme paired with Morning Mist for automatic diurnal transitions.",
    category: "diurnal",
    diurnalPairId: "morning-mist",
    backdrop: "alpine-dusk",
    material: 0,
    theme: {
      name: "Alpine Dusk",
      appearance: "dark",
      colors: { base: "#0b111e", accent: "#7cc4ff", contrast: 0.55 },
      field: { hues: ["#1e3a68", "#274c82", "#16294a", "#2b4675"], gain: 0.6 },
    },
  },
  {
    id: "solstice-day",
    label: "Solstice Day",
    description: "Warm sunlit ivory daylight theme paired with Solstice Night.",
    category: "diurnal",
    diurnalPairId: "solstice-night",
    backdrop: "coastal-sun",
    material: 0,
    theme: {
      name: "Solstice Day",
      appearance: "light",
      colors: { base: "#faf7f2", accent: "#0f6880", contrast: 0.55 },
      field: { hues: ["#cfe6ef", "#f2e5cc", "#d4e3ea", "#ede3d0"], gain: 0.5 },
    },
  },
  {
    id: "solstice-night",
    label: "Solstice Night",
    description: "Quiet midnight obsidian theme with soft sky highlights paired with Solstice Day.",
    category: "diurnal",
    diurnalPairId: "solstice-day",
    backdrop: "alpine-dusk",
    material: 0,
    theme: {
      name: "Solstice Night",
      appearance: "dark",
      colors: { base: "#0a0e18", accent: "#89ceff", contrast: 0.55 },
      field: { hues: ["#1a2f58", "#21406e", "#14223d", "#283d66"], gain: 0.55 },
    },
  },
  // Restrained festive motifs.
  {
    id: "winter-hearth",
    label: "Winter Hearth",
    description: "Restrained deep evergreen slate with warm hearth-gold highlights over Lantern Glow.",
    category: "festive",
    backdrop: "lantern-glow",
    material: 0,
    theme: {
      name: "Winter Hearth",
      appearance: "dark",
      colors: { base: "#0d1314", accent: "#f2b857", contrast: 0.55 },
      field: { hues: ["#1d4d3e", "#8f4a24", "#173c32", "#7a3624"], gain: 0.55 },
    },
  },
  {
    id: "lantern-festival",
    label: "Lantern Festival",
    description: "Deep twilight plum-slate with warm lantern-amber accents over Lantern Glow.",
    category: "festive",
    backdrop: "lantern-glow",
    material: 0,
    theme: {
      name: "Lantern Festival",
      appearance: "dark",
      colors: { base: "#120e18", accent: "#ffb866", contrast: 0.55 },
      field: { hues: ["#6e2c42", "#9e5324", "#402247", "#8a3a2b"], gain: 0.6 },
    },
  },
  {
    id: "vernal-equinox",
    label: "Vernal Equinox",
    description: "Airy festive spring palette with restrained botanical plum accents over Morning Orchard.",
    category: "festive",
    backdrop: "morning-orchard",
    material: 0,
    theme: {
      name: "Vernal Equinox",
      appearance: "light",
      colors: { base: "#faf6f7", accent: "#9e345d", contrast: 0.55 },
      field: { hues: ["#f0d4de", "#dce8dc", "#e8d6e4", "#e4ece1"], gain: 0.5 },
    },
  },
  // Science-fiction and HUD looks.
  {
    id: "neural-hud",
    label: "Neural HUD",
    description: "Deep navy with a cyan heads-up display and a node-graph wallpaper.",
    category: "scifi",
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
    category: "scifi",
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
    category: "scifi",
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
    category: "scifi",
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
    category: "scifi",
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
    category: "scifi",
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
    category: "scifi",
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
    category: "scifi",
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
    category: "scifi",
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
  const pair = preset.diurnalPairId ? presetById(preset.diurnalPairId) : undefined;
  const basePatch = themeSelectionPatch(preset.theme, current);
  const customThemeByAppearance: Record<Appearance, GitPulseTheme | null> = {
    dark: basePatch.customThemeByAppearance?.dark ?? null,
    light: basePatch.customThemeByAppearance?.light ?? null,
  };
  const backdropByAppearance: Record<Appearance, BackdropId | null> = {
    dark: current.backdropByAppearance?.dark ?? null,
    light: current.backdropByAppearance?.light ?? null,
    [appearance]: preset.backdrop,
  };
  const materialIntensity: Record<Appearance, number> = {
    ...current.materialIntensity,
    [appearance]: preset.material,
  };
  if (pair && pair.theme.appearance !== appearance) {
    customThemeByAppearance[pair.theme.appearance] = pair.theme;
    backdropByAppearance[pair.theme.appearance] = pair.backdrop;
    materialIntensity[pair.theme.appearance] = pair.material;
  }
  return {
    ...basePatch,
    customThemeByAppearance,
    backdrop: preset.backdrop,
    backdropByAppearance,
    materialIntensity,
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
  const clearBackdropSlot =
    preset && appearance && current.backdropByAppearance?.[appearance] === preset.backdrop
      ? {
          backdropByAppearance: {
            dark: current.backdropByAppearance?.dark ?? null,
            light: current.backdropByAppearance?.light ?? null,
            [appearance]: null,
          },
        }
      : {};
  return {
    customTheme: current.customTheme && sameTheme(current.customTheme, theme) ? null : current.customTheme,
    customThemeByAppearance: nextByApp,
    ...keptUnless("radiusScale"),
    ...keptUnless("fontUi"),
    ...keptUnless("fontMono"),
    ...(preset && current.backdrop === preset.backdrop ? { backdrop: APPEARANCE_DEFAULTS.backdrop } : {}),
    ...clearBackdropSlot,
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
