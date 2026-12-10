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

export interface ThemePreset {
  readonly id: string;
  readonly label: string;
  readonly description: string;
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
    backdrop: "none",
    material: 0,
    theme: {
      name: "Waylode Cobalt",
      appearance: "dark",
      colors: { base: "#060a14", accent: "#38bdf8", contrast: 0.55 },
      field: { hues: ["#0c4a6e", "#1d4ed8", "#1e3a8a", "#0369a1"], gain: 0.65 },
      ansi: {
        black: "#131c31",
        red: "#f06878",
        green: "#34d399",
        yellow: "#eab308",
        blue: "#38bdf8",
        magenta: "#b58cff",
        cyan: "#22d3ee",
        white: "#d5e0f5",
        brightBlack: "#6d7f9e",
        brightRed: "#ff94a1",
        brightGreen: "#6ee7b7",
        brightYellow: "#fde047",
        brightBlue: "#7dd3fc",
        brightMagenta: "#d8b4fe",
        brightCyan: "#67e8f9",
        brightWhite: "#f4f8ff",
      },
    },
  },
  {
    id: "lodestar",
    label: "Waylode Lodestar",
    description: "Midnight navy with a lodestar teal accent and warm amber field.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Waylode Lodestar",
      appearance: "dark",
      colors: { base: "#0a0d14", accent: "#2dd4bf", contrast: 0.55 },
      field: { hues: ["#0f766e", "#b45309", "#0369a1", "#115e59"], gain: 0.65 },
      ansi: {
        black: "#18202c",
        red: "#f07178",
        green: "#2dd4bf",
        yellow: "#f0b44c",
        blue: "#5ea4f8",
        magenta: "#c294f8",
        cyan: "#38d9c0",
        white: "#d7e2ea",
        brightBlack: "#738296",
        brightRed: "#ff99a0",
        brightGreen: "#67f0dd",
        brightYellow: "#fcd379",
        brightBlue: "#93c5fd",
        brightMagenta: "#deb8ff",
        brightCyan: "#7bf2df",
        brightWhite: "#f2f8fa",
      },
    },
  },
  {
    id: "oxblood",
    label: "VBCR Oxblood",
    description: "Deep oxblood obsidian with a crimson accent.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "VBCR Oxblood",
      appearance: "dark",
      colors: { base: "#0c0608", accent: "#ef4444", contrast: 0.55 },
      field: { hues: ["#7f1d1d", "#991b1b", "#450a0a", "#630e0e"], gain: 0.6 },
      ansi: {
        black: "#241418",
        red: "#ef5b5b",
        green: "#56c98e",
        yellow: "#e8b04b",
        blue: "#70a5f5",
        magenta: "#d678b8",
        cyan: "#4cc4c4",
        white: "#e6d8da",
        brightBlack: "#8f7177",
        brightRed: "#ff8c8c",
        brightGreen: "#82e3b0",
        brightYellow: "#fbd17a",
        brightBlue: "#9ec2ff",
        brightMagenta: "#f2a3d8",
        brightCyan: "#7fe0e0",
        brightWhite: "#fff2f3",
      },
    },
  },
  {
    id: "gilded",
    label: "Waylode Gilded",
    description: "Dark bronze surfaces with a gilded gold accent.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Waylode Gilded",
      appearance: "dark",
      colors: { base: "#0c0905", accent: "#fbbf24", contrast: 0.55 },
      field: { hues: ["#78350f", "#92400e", "#451a03", "#b45309"], gain: 0.6 },
      ansi: {
        black: "#231b12",
        red: "#eb6f5e",
        green: "#7bc46a",
        yellow: "#fbbf24",
        blue: "#6fa8eb",
        magenta: "#cc8ce0",
        cyan: "#52bfb5",
        white: "#e8dfd2",
        brightBlack: "#8f806b",
        brightRed: "#ff9b8c",
        brightGreen: "#a2e092",
        brightYellow: "#fde068",
        brightBlue: "#9cc6f8",
        brightMagenta: "#e4b2f5",
        brightCyan: "#82dcd4",
        brightWhite: "#fff8ee",
      },
    },
  },
  {
    id: "neural-hud",
    label: "Neural HUD",
    description: "Deep navy with a cyan heads-up display and a node-graph wallpaper.",
    backdrop: "neural",
    material: 0,
    theme: {
      name: "Neural HUD",
      appearance: "dark",
      colors: { base: "#06101c", accent: "#4cc9ff", contrast: 0.55 },
      field: { hues: ["#0b5f8a", "#0e8fa3", "#1d3f9e", "#0a6d7a"], gain: 0.8 },
      ansi: {
        black: "#112236",
        red: "#f4687c",
        green: "#32d69f",
        yellow: "#f2c14e",
        blue: "#4cc9ff",
        magenta: "#b88cff",
        cyan: "#26dfea",
        white: "#d3e6f7",
        brightBlack: "#6a87a6",
        brightRed: "#ff94a3",
        brightGreen: "#6bf0c2",
        brightYellow: "#ffe082",
        brightBlue: "#8ce0ff",
        brightMagenta: "#d8b8ff",
        brightCyan: "#78f3fa",
        brightWhite: "#f2faff",
      },
    },
  },
  {
    id: "reactor",
    label: "Reactor",
    description: "A glowing ringed core on dark red and gold, with a cyan accent.",
    backdrop: "reactor",
    material: 0,
    theme: {
      name: "Reactor",
      appearance: "dark",
      colors: { base: "#0d0809", accent: "#5fe1ff", contrast: 0.55 },
      field: { hues: ["#8a1a1a", "#a8741c", "#127a99", "#6b1020"], gain: 0.7 },
      ansi: {
        black: "#241719",
        red: "#f25f66",
        green: "#4cd695",
        yellow: "#f5b841",
        blue: "#5caef5",
        magenta: "#d47ee6",
        cyan: "#5fe1ff",
        white: "#e8dcde",
        brightBlack: "#91757a",
        brightRed: "#ff8f94",
        brightGreen: "#7eedb8",
        brightYellow: "#ffd675",
        brightBlue: "#94ccff",
        brightMagenta: "#eba8f7",
        brightCyan: "#99efff",
        brightWhite: "#fff5f6",
      },
    },
  },
  {
    id: "pure-black",
    label: "Pure Black",
    description: "True black surfaces and a neutral accent. No glow, no wallpaper.",
    backdrop: "none",
    material: 1,
    theme: {
      name: "Pure Black",
      appearance: "dark",
      colors: { base: "#000000", accent: "#d4d4d8", contrast: 0.5 },
      field: { hues: ["#000000", "#000000", "#000000", "#000000"], gain: 0 },
      ansi: {
        black: "#18181b",
        red: "#ef6464",
        green: "#3dd68c",
        yellow: "#eab308",
        blue: "#60a5fa",
        magenta: "#c084fc",
        cyan: "#22d3ee",
        white: "#d4d4d8",
        brightBlack: "#71717a",
        brightRed: "#fca5a5",
        brightGreen: "#6ee7b7",
        brightYellow: "#fde047",
        brightBlue: "#93c5fd",
        brightMagenta: "#e9d5ff",
        brightCyan: "#67e8f9",
        brightWhite: "#ffffff",
      },
    },
  },
  {
    id: "crimson",
    label: "Crimson",
    description: "Black with a red accent and red hex plating.",
    backdrop: "hex",
    material: 0,
    theme: {
      name: "Crimson",
      appearance: "dark",
      colors: { base: "#080505", accent: "#ff4d4d", contrast: 0.5 },
      field: { hues: ["#7a0d0d", "#4a0808", "#9a1515", "#3a0606"], gain: 0.6 },
      ansi: {
        black: "#211313",
        red: "#ff5c5c",
        green: "#4fd18b",
        yellow: "#f0b43c",
        blue: "#6ba4f8",
        magenta: "#e072b8",
        cyan: "#44c9cc",
        white: "#e5d6d6",
        brightBlack: "#8c6e6e",
        brightRed: "#ff8f8f",
        brightGreen: "#80ebaf",
        brightYellow: "#ffd270",
        brightBlue: "#9bc2ff",
        brightMagenta: "#f7a1d6",
        brightCyan: "#7ae3e6",
        brightWhite: "#fff2f2",
      },
    },
  },
  {
    id: "phosphor",
    label: "Phosphor",
    description: "A green-on-black terminal look with circuit traces.",
    backdrop: "circuit",
    material: 0,
    theme: {
      name: "Phosphor",
      appearance: "dark",
      colors: { base: "#030b06", accent: "#3dff8a", contrast: 0.5 },
      field: { hues: ["#0b5a2a", "#0a3d1f", "#127a3a", "#06301a"], gain: 0.6 },
      ansi: {
        black: "#0d2115",
        red: "#f26b6b",
        green: "#3dff8a",
        yellow: "#d9e04a",
        blue: "#58b8f5",
        magenta: "#c48cf5",
        cyan: "#32e0c4",
        white: "#cdebd8",
        brightBlack: "#5f8c71",
        brightRed: "#ff9999",
        brightGreen: "#85ffb5",
        brightYellow: "#eff582",
        brightBlue: "#8cd1ff",
        brightMagenta: "#dfb5ff",
        brightCyan: "#7af5e0",
        brightWhite: "#ebfff2",
      },
    },
  },
  {
    id: "synthwave",
    label: "Synthwave",
    description: "Purple dusk with a magenta accent and a retro horizon.",
    backdrop: "horizon",
    material: 0,
    theme: {
      name: "Synthwave",
      appearance: "dark",
      colors: { base: "#120a1f", accent: "#ff5fd2", contrast: 0.5 },
      field: { hues: ["#6a1b9a", "#b0207a", "#3a1e8a", "#c2410c"], gain: 0.8 },
      ansi: {
        black: "#24163a",
        red: "#ff5e8e",
        green: "#42e3a8",
        yellow: "#ffca58",
        blue: "#68a8ff",
        magenta: "#ff66d9",
        cyan: "#3ce6f2",
        white: "#e6dcf5",
        brightBlack: "#8a75ad",
        brightRed: "#ff94b4",
        brightGreen: "#7ef5c8",
        brightYellow: "#ffe08c",
        brightBlue: "#9cc7ff",
        brightMagenta: "#ff9ee7",
        brightCyan: "#82f3fa",
        brightWhite: "#faf5ff",
      },
    },
  },
  // Developer looks.
  {
    id: "amber-crt",
    label: "Amber CRT",
    description: "An amber phosphor terminal with scanlines and a git log on the glass.",
    backdrop: "scanlines",
    material: 0,
    theme: {
      name: "Amber CRT",
      appearance: "dark",
      colors: { base: "#0c0700", accent: "#ffb000", contrast: 0.5 },
      field: { hues: ["#6b3f00", "#8a5200", "#4a2a00", "#a86400"], gain: 0.6 },
      ansi: {
        black: "#241808",
        red: "#f26c52",
        green: "#8fd158",
        yellow: "#ffb000",
        blue: "#6ea8f0",
        magenta: "#d988d4",
        cyan: "#58c7b8",
        white: "#f0dfc0",
        brightBlack: "#947d56",
        brightRed: "#ff9985",
        brightGreen: "#b5eb88",
        brightYellow: "#ffd059",
        brightBlue: "#9cc5fa",
        brightMagenta: "#efb0eb",
        brightCyan: "#88e3d6",
        brightWhite: "#fff5e0",
      },
    },
  },
  {
    id: "blueprint",
    label: "Blueprint",
    description: "Drafting blue with a pale cyan accent over a technical drawing.",
    backdrop: "blueprint",
    material: 0,
    theme: {
      name: "Blueprint",
      appearance: "dark",
      colors: { base: "#071a33", accent: "#8fd0ff", contrast: 0.55 },
      field: { hues: ["#0b3d7a", "#12528f", "#0a2f5e", "#1a6aa8"], gain: 0.6 },
      ansi: {
        black: "#122e54",
        red: "#f57684",
        green: "#4ade9e",
        yellow: "#f5c85c",
        blue: "#74b9ff",
        magenta: "#c699ff",
        cyan: "#5ce1e6",
        white: "#dcecff",
        brightBlack: "#799bc4",
        brightRed: "#ffa3ad",
        brightGreen: "#82f2c0",
        brightYellow: "#ffe08c",
        brightBlue: "#a8d5ff",
        brightMagenta: "#dfc2ff",
        brightCyan: "#99f2f5",
        brightWhite: "#f5faff",
      },
    },
  },
  {
    id: "midnight-ide",
    label: "Midnight IDE",
    description: "A soft charcoal editor with a lavender accent and pink highlights.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Midnight IDE",
      appearance: "dark",
      colors: { base: "#1c1d26", accent: "#b38cff", contrast: 0.5 },
      field: { hues: ["#5b3e9e", "#9c3f80", "#2f4a8a", "#3e8a6b"], gain: 0.6 },
      ansi: {
        black: "#2c2e3d",
        red: "#f4788b",
        green: "#62d69e",
        yellow: "#f0c66c",
        blue: "#7cb4fa",
        magenta: "#c49bff",
        cyan: "#5cd4de",
        white: "#e1e3f0",
        brightBlack: "#8c90ab",
        brightRed: "#ffa3b1",
        brightGreen: "#8eedbe",
        brightYellow: "#fce09c",
        brightBlue: "#a8ceff",
        brightMagenta: "#dfc4ff",
        brightCyan: "#92eaf0",
        brightWhite: "#f7f8fc",
      },
    },
  },
  {
    id: "arctic",
    label: "Arctic",
    description: "Cool slate greys with a frost-blue accent.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Arctic",
      appearance: "dark",
      colors: { base: "#232a36", accent: "#7fc8d8", contrast: 0.5 },
      field: { hues: ["#3b5a7a", "#4f7a8f", "#2e4560", "#5f6f8f"], gain: 0.5 },
      ansi: {
        black: "#323c4d",
        red: "#f0848c",
        green: "#7ad49e",
        yellow: "#ebd07c",
        blue: "#82b8f5",
        magenta: "#c6a4e8",
        cyan: "#7fc8d8",
        white: "#e2e9f2",
        brightBlack: "#8f9eb5",
        brightRed: "#ffaab0",
        brightGreen: "#a2e8be",
        brightYellow: "#fae5a5",
        brightBlue: "#acd2fa",
        brightMagenta: "#dec7f5",
        brightCyan: "#a8e1ed",
        brightWhite: "#f7fafd",
      },
    },
  },
  {
    id: "solar-dark",
    label: "Solar Dark",
    description: "Deep teal surfaces with a warm yellow accent, easy on long sessions.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Solar Dark",
      appearance: "dark",
      colors: { base: "#04262e", accent: "#e0a500", contrast: 0.5 },
      field: { hues: ["#0d5560", "#7a5a0a", "#124a6a", "#5a6a10"], gain: 0.5 },
      ansi: {
        black: "#0d3945",
        red: "#f07268",
        green: "#88c448",
        yellow: "#e0a500",
        blue: "#5aa8f0",
        magenta: "#d884b8",
        cyan: "#3ec4b8",
        white: "#dbe8e6",
        brightBlack: "#74969e",
        brightRed: "#ff9b93",
        brightGreen: "#b0e075",
        brightYellow: "#f7c948",
        brightBlue: "#8cc4f8",
        brightMagenta: "#f0add6",
        brightCyan: "#75e3d9",
        brightWhite: "#f2faf8",
      },
    },
  },
  {
    id: "daylight",
    label: "Daylight",
    description: "A crisp white editor look with a clear blue accent.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Daylight",
      appearance: "light",
      colors: { base: "#fafbfc", accent: "#0a63c9", contrast: 0.5 },
      field: { hues: ["#c9dcf5", "#d8e6f7", "#c4d4ec", "#e0ebf8"], gain: 0.5 },
      ansi: {
        black: "#1f242d",
        red: "#a61d24",
        green: "#0b6e39",
        yellow: "#7c5200",
        blue: "#0a57b8",
        magenta: "#6f2dbd",
        cyan: "#0a6378",
        white: "#545d69",
        brightBlack: "#5c6675",
        brightRed: "#cf222e",
        brightGreen: "#118244",
        brightYellow: "#966100",
        brightBlue: "#1a6ee0",
        brightMagenta: "#8a3ffc",
        brightCyan: "#0e7a94",
        brightWhite: "#38404d",
      },
    },
  },
  // Science-fiction looks.
  {
    id: "nebula",
    label: "Nebula",
    description: "Violet and teal gas clouds in a starfield, with a lilac accent.",
    backdrop: "nebula",
    material: 0,
    theme: {
      name: "Nebula",
      appearance: "dark",
      colors: { base: "#07050f", accent: "#c09cff", contrast: 0.55 },
      field: { hues: ["#5a1fa8", "#137f86", "#8a2a6a", "#2a2f9e"], gain: 0.8 },
      ansi: {
        black: "#19132b",
        red: "#f26b8a",
        green: "#42d9a8",
        yellow: "#f2c15c",
        blue: "#6ea8ff",
        magenta: "#c09cff",
        cyan: "#38d8e0",
        white: "#e2dcf5",
        brightBlack: "#7f72a3",
        brightRed: "#ff99b0",
        brightGreen: "#7bf0c8",
        brightYellow: "#ffe08f",
        brightBlue: "#9ec5ff",
        brightMagenta: "#dfc4ff",
        brightCyan: "#7ef0f5",
        brightWhite: "#f8f5ff",
      },
    },
  },
  {
    id: "orbital",
    label: "Orbital",
    description: "A ringed planet and orbit tracks on black, with an apricot accent.",
    backdrop: "orbit",
    material: 0,
    theme: {
      name: "Orbital",
      appearance: "dark",
      colors: { base: "#05070d", accent: "#ffb36b", contrast: 0.55 },
      field: { hues: ["#8a4a1e", "#1e3a6a", "#a8642a", "#2a2f4a"], gain: 0.6 },
      ansi: {
        black: "#151a29",
        red: "#f26d68",
        green: "#48cf94",
        yellow: "#ffb36b",
        blue: "#66a6f5",
        magenta: "#cc8ce8",
        cyan: "#44cad4",
        white: "#e3e0dc",
        brightBlack: "#798096",
        brightRed: "#ff9b96",
        brightGreen: "#7ce8b8",
        brightYellow: "#ffd09c",
        brightBlue: "#99c4ff",
        brightMagenta: "#e5b5fa",
        brightCyan: "#7ce3eb",
        brightWhite: "#faf7f2",
      },
    },
  },
  {
    id: "neon-city",
    label: "Neon City",
    description: "A night skyline in magenta and cyan, with a cyan accent.",
    backdrop: "skyline",
    material: 0,
    theme: {
      name: "Neon City",
      appearance: "dark",
      colors: { base: "#0d0518", accent: "#36e3ff", contrast: 0.55 },
      field: { hues: ["#8a1a7a", "#13708a", "#4a1a8a", "#a8205a"], gain: 0.8 },
      ansi: {
        black: "#1f1233",
        red: "#ff5c8a",
        green: "#3ce3a0",
        yellow: "#ffd15c",
        blue: "#5ea8ff",
        magenta: "#f566e0",
        cyan: "#36e3ff",
        white: "#e6dff5",
        brightBlack: "#8570a6",
        brightRed: "#ff94b3",
        brightGreen: "#7bf5c2",
        brightYellow: "#ffe38f",
        brightBlue: "#94c6ff",
        brightMagenta: "#ff9ef0",
        brightCyan: "#82f0ff",
        brightWhite: "#faf5ff",
      },
    },
  },
  {
    id: "hyperspace",
    label: "Hyperspace",
    description: "Star streaks rushing toward a bright core, with an ice-blue accent.",
    backdrop: "warp",
    material: 0,
    theme: {
      name: "Hyperspace",
      appearance: "dark",
      colors: { base: "#02030a", accent: "#8fb8ff", contrast: 0.55 },
      field: { hues: ["#1a2f8a", "#2a5aa8", "#101a5a", "#3a4ab0"], gain: 0.7 },
      ansi: {
        black: "#11162b",
        red: "#f06c7e",
        green: "#3ed49a",
        yellow: "#f0c254",
        blue: "#7aa8ff",
        magenta: "#b894ff",
        cyan: "#44d4f0",
        white: "#dce4f7",
        brightBlack: "#707ca3",
        brightRed: "#ff99a7",
        brightGreen: "#75ebc0",
        brightYellow: "#ffe087",
        brightBlue: "#acc9ff",
        brightMagenta: "#d9bfff",
        brightCyan: "#82e8fa",
        brightWhite: "#f5f8ff",
      },
    },
  },
  {
    id: "paper",
    label: "Paper",
    description: "A warm light theme with a rust accent.",
    backdrop: "none",
    material: 0,
    theme: {
      name: "Paper",
      appearance: "light",
      colors: { base: "#f6f1e7", accent: "#b4410f", contrast: 0.5 },
      field: { hues: ["#f2c48d", "#e8a87c", "#d9b38c", "#f0d5a8"], gain: 0.5 },
      ansi: {
        black: "#2b231b",
        red: "#9e241b",
        green: "#256629",
        yellow: "#7a4e00",
        blue: "#1e4e8c",
        magenta: "#732d7a",
        cyan: "#135f69",
        white: "#5c5043",
        brightBlack: "#635648",
        brightRed: "#bf2e22",
        brightGreen: "#2e7a34",
        brightYellow: "#915d00",
        brightBlue: "#2662b0",
        brightMagenta: "#8c3896",
        brightCyan: "#187380",
        brightWhite: "#42372c",
      },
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
  current: Pick<AppearancePrefs, "materialIntensity" | "customThemeByAppearance">,
): Partial<AppearancePrefs> {
  const appearance: Appearance = preset.theme.appearance;
  return {
    ...themeSelectionPatch(preset.theme, current),
    backdrop: preset.backdrop,
    materialIntensity: { ...current.materialIntensity, [appearance]: preset.material },
  };
}

type ClearableFields = "customTheme" | "customThemeByAppearance" | "backdrop" | "materialIntensity" | "radiusScale" | "fontUi" | "fontMono";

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
  return {
    customTheme: current.customTheme && sameTheme(current.customTheme, theme) ? null : current.customTheme,
    customThemeByAppearance: nextByApp,
    ...keptUnless("radiusScale"),
    ...keptUnless("fontUi"),
    ...keptUnless("fontMono"),
    ...(preset && current.backdrop === preset.backdrop ? { backdrop: APPEARANCE_DEFAULTS.backdrop } : {}),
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
