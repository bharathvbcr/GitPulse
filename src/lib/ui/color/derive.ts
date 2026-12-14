/**
 * Linear-style theme derivation: three inputs (`base`, `accent`, `contrast`)
 * plus an appearance become the whole `--c-*` colour set, as `R G B` triplets
 * in the format app.css declares them in.
 *
 * Surfaces and ink are not hand-tuned. The lightness / chroma / hue offsets of
 * `surface`, `surface-hover`, `border`, `text` and `text-muted` from `bg` are
 * measured, at module load, from the triplets app.css ships (`SHIPPED_LADDER`
 * below). Applied to the shipped base at contrast 0.5 they give those triplets
 * back exactly; applied to another base they keep the same optical spacing.
 * `derive.test.ts` reads app.css and fails if `SHIPPED_LADDER` drifts from it.
 *
 * Everything that is read as text, an accent or a status colour then goes
 * through `ensureContrast` against the worst surface. A colour the guard
 * refuses is reported by key; it is never returned as if it had passed.
 */
import { NON_TEXT_MIN, TEXT_MIN, ensureContrast } from "./guard";
import {
  clampToGamut,
  contrastRatio,
  formatHex,
  formatTriplet,
  normalizeHue,
  oklchToRgb,
  parseHex,
  relativeLuminance,
  rgbToOklch,
  type Oklch,
  type Rgb,
} from "./oklch";

export type Appearance = "dark" | "light";

/** The `--c-*` names this module produces. */
export const TOKEN_KEYS = [
  "--c-bg",
  "--c-surface",
  "--c-surface-hover",
  "--c-border",
  "--c-text",
  "--c-text-muted",
  "--c-text-faint",
  "--c-accent",
  "--c-on-accent",
  "--c-ok",
  "--c-on-ok",
  "--c-warn",
  "--c-on-warn",
  "--c-danger",
  "--c-on-danger",
  "--c-info",
  "--c-on-info",
  "--c-unknown",
  "--c-on-unknown",
] as const;

export type TokenKey = (typeof TOKEN_KEYS)[number];

/**
 * The code-colour roles (`--c-syntax-*`). They are not part of `TOKEN_KEYS`
 * because they are not `R G B` triplets: app.css declares them as `oklch()`
 * colours and a derived palette answers with `rgb()`, both used directly as a
 * `<color>`.
 */
export const SYNTAX_KEYS = [
  "--c-syntax-keyword",
  "--c-syntax-type",
  "--c-syntax-string",
  "--c-syntax-number",
  "--c-syntax-function",
  "--c-syntax-operator",
  "--c-syntax-attribute",
  "--c-syntax-property",
  "--c-syntax-regex",
  "--c-syntax-variable",
  "--c-syntax-punctuation",
] as const;

export type SyntaxKey = (typeof SYNTAX_KEYS)[number];

/**
 * The 16 terminal ANSI roles (`--gp-ansi-*`), derived in OKLCH and guarded
 * against `--c-surface` (`--bg-terminal`) at `TEXT_MIN` (4.5:1). Emitted as
 * solid `#rrggbb` hex strings so xterm preserves its opaque WebGL fast-path.
 */
export const ANSI_KEYS = [
  "--gp-ansi-black",
  "--gp-ansi-red",
  "--gp-ansi-green",
  "--gp-ansi-yellow",
  "--gp-ansi-blue",
  "--gp-ansi-magenta",
  "--gp-ansi-cyan",
  "--gp-ansi-white",
  "--gp-ansi-bright-black",
  "--gp-ansi-bright-red",
  "--gp-ansi-bright-green",
  "--gp-ansi-bright-yellow",
  "--gp-ansi-bright-blue",
  "--gp-ansi-bright-magenta",
  "--gp-ansi-bright-cyan",
  "--gp-ansi-bright-white",
] as const;

export type AnsiKey = (typeof ANSI_KEYS)[number];

/**
 * The syntax colours app.css ships, per appearance, as the OKLCH it declares.
 * Transcribed; `derive.syntax.test.ts` compares every one with the stylesheet.
 * They are the starting point for a custom palette: the guard moves lightness
 * only when the derived code background needs it.
 */
export const SHIPPED_SYNTAX: Readonly<Record<Appearance, Readonly<Record<SyntaxKey, Oklch>>>> = {
  dark: {
    "--c-syntax-keyword": { l: 0.815, c: 0.116, h: 305 },
    "--c-syntax-type": { l: 0.8, c: 0.11, h: 205 },
    "--c-syntax-string": { l: 0.8, c: 0.12, h: 150 },
    "--c-syntax-number": { l: 0.82, c: 0.13, h: 70 },
    "--c-syntax-function": { l: 0.805, c: 0.099, h: 255 },
    "--c-syntax-operator": { l: 0.82, c: 0.103, h: 10 },
    "--c-syntax-attribute": { l: 0.82, c: 0.11, h: 100 },
    "--c-syntax-property": { l: 0.82, c: 0.105, h: 235 },
    "--c-syntax-regex": { l: 0.82, c: 0.125, h: 345 },
    "--c-syntax-variable": { l: 0.81, c: 0.097, h: 280 },
    "--c-syntax-punctuation": { l: 0.805, c: 0.03, h: 265 },
  },
  light: {
    "--c-syntax-keyword": { l: 0.45, c: 0.15, h: 305 },
    "--c-syntax-type": { l: 0.425, c: 0.072, h: 205 },
    "--c-syntax-string": { l: 0.42, c: 0.115, h: 150 },
    "--c-syntax-number": { l: 0.44, c: 0.095, h: 70 },
    "--c-syntax-function": { l: 0.435, c: 0.143, h: 255 },
    "--c-syntax-operator": { l: 0.45, c: 0.15, h: 10 },
    "--c-syntax-attribute": { l: 0.43, c: 0.089, h: 100 },
    "--c-syntax-property": { l: 0.43, c: 0.091, h: 235 },
    "--c-syntax-regex": { l: 0.45, c: 0.14, h: 345 },
    "--c-syntax-variable": { l: 0.445, c: 0.15, h: 280 },
    "--c-syntax-punctuation": { l: 0.435, c: 0.03, h: 265 },
  },
};

/** Alpha of the selected-line tint and legacy single diff tint that code is read over. */
export const CODE_TINT_ALPHA = 0.15;
/** Bounded diff row and inline word-diff alphas (matching DiffViewer.svelte). */
export const DIFF_ROW_REST_ALPHA = 0.12;
export const DIFF_ROW_HOVER_ALPHA = 0.16;
export const DIFF_WORD_ALPHA = 0.12;
/** Effective alpha of a word-diff span layered over a resting diff row (22.56%). */
export const DIFF_WORD_REST_ALPHA = 1 - (1 - DIFF_ROW_REST_ALPHA) * (1 - DIFF_WORD_ALPHA);
/** Effective alpha of a word-diff span layered over a hovered diff row (26.08%, <= 26.1% ceiling). */
export const DIFF_WORD_HOVER_ALPHA = 1 - (1 - DIFF_ROW_HOVER_ALPHA) * (1 - DIFF_WORD_ALPHA);

/** The syntax floor: 4.5:1 plus headroom for the rounding to whole `rgb()` channels. */
export const SYNTAX_MIN = TEXT_MIN + 0.05;

export interface DeriveInputs {
  /** Surface hue and lightness. `#rgb` or `#rrggbb`. */
  readonly base: string;
  readonly accent: string;
  /** 0..1: how far apart the surface steps sit. 0.5 is the shipped ladder. */
  readonly contrast: number;
  /** Optional hex overrides for single roles; still guarded. */
  readonly ok?: string;
  readonly warn?: string;
  readonly danger?: string;
  readonly info?: string;
  readonly text?: string;
  readonly textMuted?: string;
  /** Optional hex overrides for syntax tokens; still guarded against codeBackgrounds. */
  readonly syntax?: Readonly<Partial<Record<SyntaxKey, string>>>;
  /** Optional hex overrides for ANSI terminal channels; still guarded against `--c-surface`. */
  readonly ansi?: Readonly<Partial<Record<AnsiKey, string>>>;
}

/**
 * The ladder app.css declares under `html.dark` and `html.light`. Transcribed;
 * `derive.test.ts` compares every triplet with the stylesheet.
 */
export const SHIPPED_LADDER = {
  dark: {
    bg: [11, 14, 23],
    surface: [20, 26, 41],
    surfaceHover: [31, 39, 58],
    border: [100, 112, 139],
    text: [233, 237, 248],
    textMuted: [148, 161, 190],
  },
  light: {
    bg: [243, 244, 250],
    surface: [255, 255, 255],
    surfaceHover: [236, 238, 248],
    border: [96, 104, 136],
    text: [34, 40, 62],
    textMuted: [99, 108, 134],
  },
} as const satisfies Record<Appearance, Record<string, Rgb>>;

/** Contrast value at which the shipped ladder is reproduced. */
export const SHIPPED_CONTRAST = 0.5;

/** `#rrggbb` of the shipped `--c-bg` per appearance. */
export const SHIPPED_BASE_HEX: Readonly<Record<Appearance, string>> = {
  dark: "#0b0e17",
  light: "#f3f4fa",
};

/**
 * [brief] Chroma ceiling for the base, so a vivid base still yields a usable
 * grey ladder. It caps the base only: the shipped hover and border steps are
 * measured at C 0.037 and 0.045, so capping every step would not reproduce them.
 */
export const BASE_CHROMA_CAP = 0.03;

/**
 * [brief] Status hues in degrees (ok 150, warn 75, danger 20, info 240); the
 * design spec fixes them, they are not measured. `unknown` has no hue of its
 * own: it takes the base hue at chroma 0.
 */
export const STATUS_HUES = { ok: 150, warn: 75, danger: 20, info: 240 } as const;

/**
 * [brief] Spec text ladder, dark: text L 93, muted L 68, faint L 52. Faint sits
 * 0.16 of lightness beyond muted; that difference is the only part of the spec
 * ladder used, because text and muted themselves are measured from app.css
 * (L 94.6 and 70.9, not the spec's rounded 93 and 68).
 */
export const FAINT_LIGHTNESS_STEP = 0.16;

/**
 * Starting point for status colours, before the guard sets the final lightness.
 * Chosen to be in the right region for each appearance, not measured.
 */
const STATUS_START = {
  dark: { l: 0.78, c: 0.15 },
  light: { l: 0.48, c: 0.14 },
} as const;
const UNKNOWN_START = { dark: 0.7, light: 0.5 } as const;

interface Offset {
  readonly dl: number;
  readonly dc: number;
  readonly dh: number;
}

type LadderRole = "surface" | "surfaceHover" | "border" | "text" | "textMuted";

function signedHueDelta(from: number, to: number): number {
  const wrapped = normalizeHue(to - from);
  return wrapped > 180 ? wrapped - 360 : wrapped;
}

/** Offset of one shipped colour from the shipped `bg`, measured in OKLCH. */
function measureOffset(color: Rgb, bg: Rgb): Offset {
  const target = rgbToOklch(color);
  const origin = rgbToOklch(bg);
  const achromatic = target.c < 1e-3;
  return {
    dl: target.l - origin.l,
    dc: target.c - origin.c,
    // An achromatic step (the white card) has no hue to rotate toward.
    dh: achromatic ? 0 : signedHueDelta(origin.h, target.h),
  };
}

function measureLadder(appearance: Appearance): Record<LadderRole, Offset> {
  const ladder = SHIPPED_LADDER[appearance];
  return {
    surface: measureOffset(ladder.surface, ladder.bg),
    surfaceHover: measureOffset(ladder.surfaceHover, ladder.bg),
    border: measureOffset(ladder.border, ladder.bg),
    text: measureOffset(ladder.text, ladder.bg),
    textMuted: measureOffset(ladder.textMuted, ladder.bg),
  };
}

const OFFSETS: Readonly<Record<Appearance, Record<LadderRole, Offset>>> = {
  dark: measureLadder("dark"),
  light: measureLadder("light"),
};

/** Measured offsets, exposed so tests can show the numbers behind the ladder. */
export function ladderOffsets(appearance: Appearance): Readonly<Record<LadderRole, Offset>> {
  return OFFSETS[appearance];
}

export interface GuardReportEntry {
  readonly key: TokenKey | SyntaxKey | AnsiKey;
  /** The colour before the guard, as RGB channels. */
  readonly requested: Rgb;
  readonly minimum: number;
  readonly ratio: number;
  readonly adjusted: boolean;
}

export interface DeriveFailure {
  /** The input or token that could not be honoured. */
  readonly key: string;
  readonly message: string;
  /** The best ratio reached, when the guard refused a colour. */
  readonly ratio?: number;
  readonly minimum?: number;
}

export type DeriveResult =
  | {
      readonly ok: true;
      /** `R G B` triplets keyed by CSS custom property. */
      readonly tokens: Readonly<Record<TokenKey, string>>;
      /** `rgb()` colours for the code roles, each held to 4.5:1 on the derived code background. */
      readonly syntax: Readonly<Record<SyntaxKey, string>>;
      /** Solid `#rrggbb` colours for the 16 terminal ANSI channels, each held to 4.5:1 on `--c-surface`. */
      readonly ansi: Readonly<Record<AnsiKey, string>>;
      /** One entry per guarded token: what the guard measured and whether it moved. */
      readonly report: readonly GuardReportEntry[];
    }
  | { readonly ok: false; readonly failures: readonly DeriveFailure[] };

function placeAt(base: Oklch, offset: Offset, scale: number): Oklch {
  return {
    l: Math.min(1, Math.max(0, base.l + offset.dl * scale)),
    c: Math.max(0, base.c + offset.dc * scale),
    h: normalizeHue(base.h + offset.dh * scale),
  };
}

function worstSurface(fg: Rgb, surfaces: readonly Rgb[]): Rgb {
  let worst = surfaces[0];
  let worstRatio = contrastRatio(fg, worst);
  for (const surface of surfaces) {
    const ratio = contrastRatio(fg, surface);
    if (ratio < worstRatio) {
      worst = surface;
      worstRatio = ratio;
    }
  }
  return worst;
}

/**
 * Derives the palette. `contrast` scales every offset from `bg` linearly
 * (`contrast / 0.5`), so 0 collapses the ladder onto the base and 1 doubles it.
 */
export function deriveTokens(inputs: DeriveInputs, appearance: Appearance): DeriveResult {
  const failures: DeriveFailure[] = [];
  const parsed = (key: string, value: unknown): Rgb | null => {
    const rgb = parseHex(value);
    if (!rgb) failures.push({ key, message: "must be a #rgb or #rrggbb color" });
    return rgb;
  };

  const base = parsed("base", inputs.base);
  const accent = parsed("accent", inputs.accent);
  const optional = (
    key: "ok" | "warn" | "danger" | "info" | "text" | "textMuted",
  ): Rgb | undefined => {
    const value: unknown = inputs[key];
    if (value === undefined) return undefined;
    return parsed(key, value) ?? undefined;
  };
  const overrides = {
    ok: optional("ok"),
    warn: optional("warn"),
    danger: optional("danger"),
    info: optional("info"),
    text: optional("text"),
    textMuted: optional("textMuted"),
  };
  const syntaxOverrides = new Map<SyntaxKey, Rgb>();
  if (inputs.syntax) {
    for (const key of SYNTAX_KEYS) {
      const value: unknown = inputs.syntax[key];
      if (value === undefined) continue;
      const rgb = parsed(key, value);
      if (rgb) syntaxOverrides.set(key, rgb);
    }
  }
  const ansiOverrides = new Map<AnsiKey, Rgb>();
  if (inputs.ansi) {
    for (const key of ANSI_KEYS) {
      const value: unknown = inputs.ansi[key];
      if (value === undefined) continue;
      const rgb = parsed(key, value);
      if (rgb) ansiOverrides.set(key, rgb);
    }
  }
  if (typeof inputs.contrast !== "number" || !Number.isFinite(inputs.contrast) || inputs.contrast < 0 || inputs.contrast > 1) {
    failures.push({ key: "contrast", message: "must be a number from 0 to 1" });
  }
  if (!base || !accent || failures.length > 0) return { ok: false, failures };

  const scale = inputs.contrast / SHIPPED_CONTRAST;
  const offsets = OFFSETS[appearance];
  const origin = rgbToOklch(base);
  const anchor: Oklch = { l: origin.l, c: Math.min(origin.c, BASE_CHROMA_CAP), h: origin.h };

  const bg = oklchToRgb(anchor);
  const surface = oklchToRgb(placeAt(anchor, offsets.surface, scale));
  const surfaceHover = oklchToRgb(placeAt(anchor, offsets.surfaceHover, scale));
  const border = oklchToRgb(placeAt(anchor, offsets.border, scale));
  const surfaces: readonly Rgb[] = [bg, surface, surfaceHover];

  const resolved = new Map<TokenKey | SyntaxKey | AnsiKey, Rgb>([
    ["--c-bg", bg],
    ["--c-surface", surface],
    ["--c-surface-hover", surfaceHover],
  ]);
  const report: GuardReportEntry[] = [];

  /** Runs `requested` through the guard against the worst of `against`. */
  const guard = (
    key: TokenKey | SyntaxKey | AnsiKey,
    requested: Rgb,
    against: readonly Rgb[],
    minimum: number,
    allowFlip = false,
  ): Rgb => {
    const firstWorst = worstSurface(requested, against);
    let result = ensureContrast(requested, firstWorst, minimum);
    let adjusted = result.ok ? result.adjusted : false;
    if (!result.ok && allowFlip) {
      // An imported dark syntax/ANSI colour in a dark theme can sit slightly
      // darker than a hover-tinted surface, causing ensureContrast to walk
      // toward black. Retry from the legible side of the surface in the same hue.
      const bgLum = relativeLuminance(firstWorst);
      const fgLum = relativeLuminance(requested);
      const wrongSide = bgLum < 0.18 ? fgLum <= bgLum : fgLum >= bgLum;
      if (wrongSide) {
        const lch = rgbToOklch(requested);
        const bgLightnesses = against.map((s) => rgbToOklch(s).l);
        const targetL =
          bgLum < 0.18
            ? Math.min(0.95, Math.max(...bgLightnesses) + 0.05)
            : Math.max(0.05, Math.min(...bgLightnesses) - 0.05);
        const flipped = oklchToRgb(clampToGamut({ l: targetL, c: lch.c, h: lch.h }));
        const retry = ensureContrast(flipped, worstSurface(flipped, against), minimum);
        if (retry.ok) {
          result = retry;
          adjusted = true;
        }
      }
    }
    if (!result.ok) {
      failures.push({
        key,
        message: `cannot reach ${minimum}:1 against its surface`,
        ratio: result.ratio,
        minimum,
      });
      return requested;
    }
    // Moving away from the initial worst surface can make another surface the
    // new worst (e.g. a light border moving darker past a white hover surface
    // toward a grey bg); allow one convergence pass against the new worst.
    let color = result.color;
    let weakest = Math.min(...against.map((surfaceRgb) => contrastRatio(color, surfaceRgb)));
    if (weakest < minimum) {
      const nextWorst = worstSurface(color, against);
      const converged = ensureContrast(color, nextWorst, minimum);
      if (converged.ok) {
        color = converged.color;
        adjusted = adjusted || converged.adjusted;
        weakest = Math.min(...against.map((surfaceRgb) => contrastRatio(color, surfaceRgb)));
      }
    }
    if (weakest < minimum) {
      failures.push({
        key,
        message: `reaches ${minimum}:1 against one surface but not all`,
        ratio: weakest,
        minimum,
      });
    }
    report.push({ key, requested, minimum, ratio: weakest, adjusted });
    resolved.set(key, color);
    return color;
  };

  // Borders and panel outlines: WCAG 2.1 non-text contrast (3.0:1) over every surface.
  guard("--c-border", border, surfaces, NON_TEXT_MIN);

  // Ink.
  const mutedPlaced = placeAt(anchor, offsets.textMuted, scale);
  const faintDirection = appearance === "dark" ? -1 : 1;
  const faintPlaced: Oklch = {
    ...mutedPlaced,
    l: Math.min(1, Math.max(0, mutedPlaced.l + faintDirection * FAINT_LIGHTNESS_STEP * scale)),
  };
  guard("--c-text", overrides.text ?? oklchToRgb(placeAt(anchor, offsets.text, scale)), surfaces, TEXT_MIN);
  guard("--c-text-muted", overrides.textMuted ?? oklchToRgb(mutedPlaced), surfaces, TEXT_MIN);
  guard("--c-text-faint", oklchToRgb(faintPlaced), surfaces, TEXT_MIN);

  // Accent, and the ink that sits on an accent fill.
  const accentColor = guard("--c-accent", accent, surfaces, TEXT_MIN);
  const darkInk = oklchToRgb({ l: 0.1, c: 0.01, h: anchor.h });
  const WHITE: Rgb = [255, 255, 255];
  /** White when it reads on the fill, otherwise a near-black. */
  const inkOn = (key: TokenKey, fill: Rgb): void => {
    const ink = contrastRatio(WHITE, fill) >= TEXT_MIN ? WHITE : darkInk;
    const ratio = contrastRatio(ink, fill);
    if (ratio < TEXT_MIN) {
      failures.push({ key, message: `no ink reaches ${TEXT_MIN}:1 on this fill`, ratio, minimum: TEXT_MIN });
    }
    report.push({ key, requested: ink, minimum: TEXT_MIN, ratio, adjusted: false });
    resolved.set(key, ink);
  };
  inkOn("--c-on-accent", accentColor);

  // Status. Hues are fixed; lightness and chroma adapt to the appearance.
  const start = STATUS_START[appearance];
  const statusRoles = [
    ["--c-ok", "--c-on-ok", "ok"],
    ["--c-warn", "--c-on-warn", "warn"],
    ["--c-danger", "--c-on-danger", "danger"],
    ["--c-info", "--c-on-info", "info"],
  ] as const;
  for (const [key, onKey, role] of statusRoles) {
    const requested = overrides[role] ?? oklchToRgb({ l: start.l, c: start.c, h: STATUS_HUES[role] });
    inkOn(onKey, guard(key, requested, surfaces, TEXT_MIN));
  }
  const unknown = guard(
    "--c-unknown",
    oklchToRgb({ l: UNKNOWN_START[appearance], c: 0, h: anchor.h }),
    surfaces,
    TEXT_MIN,
  );
  inkOn("--c-on-unknown", unknown);

  // Code. It is read over the three surfaces and over the paints the viewers
  // lay on them: the added and removed row tints, compounded rest and hover
  // inline word-diff tints, and the selected-line tint.
  const okFill = resolved.get("--c-ok");
  const dangerFill = resolved.get("--c-danger");
  const accentFill = resolved.get("--c-accent");
  // A refused status or accent colour has already failed the palette; there is
  // no tint to measure against, and the palette is not applied either way.
  if (failures.length === 0 && okFill && dangerFill && accentFill) {
    const mixOver = (fill: Rgb, surfaceRgb: Rgb, alpha: number): Rgb => [
      fill[0] * alpha + surfaceRgb[0] * (1 - alpha),
      fill[1] * alpha + surfaceRgb[1] * (1 - alpha),
      fill[2] * alpha + surfaceRgb[2] * (1 - alpha),
    ];
    const codeBackgrounds: Rgb[] = [...surfaces];
    for (const surfaceRgb of surfaces) {
      codeBackgrounds.push(mixOver(accentFill, surfaceRgb, CODE_TINT_ALPHA));
      for (const fill of [okFill, dangerFill]) {
        codeBackgrounds.push(
          mixOver(fill, surfaceRgb, CODE_TINT_ALPHA),
          mixOver(fill, surfaceRgb, DIFF_WORD_REST_ALPHA),
          mixOver(fill, surfaceRgb, DIFF_WORD_HOVER_ALPHA),
        );
      }
    }
    for (const key of SYNTAX_KEYS) {
      const requested = syntaxOverrides.get(key) ?? oklchToRgb(clampToGamut(SHIPPED_SYNTAX[appearance][key]));
      guard(key, requested, codeBackgrounds, SYNTAX_MIN, true);
    }
  }

  // Terminal ANSI (16 channels) derived in OKLCH and guarded against `--c-surface` (`--bg-terminal`).
  if (failures.length === 0) {
    const terminalBg: readonly Rgb[] = [surface];
    const surfaceDark = relativeLuminance(surface) < 0.18;
    const dangerRgb = resolved.get("--c-danger")!;
    const okRgb = resolved.get("--c-ok")!;
    const warnRgb = resolved.get("--c-warn")!;
    const infoRgb = resolved.get("--c-info")!;
    const keywordRgb = resolved.get("--c-syntax-keyword")!;
    const typeRgb = resolved.get("--c-syntax-type")!;

    const normalSeeds: ReadonlyArray<readonly [AnsiKey, Rgb]> = [
      [
        "--gp-ansi-black",
        oklchToRgb(clampToGamut({ l: surfaceDark ? 0.62 : 0.22, c: surfaceDark ? 0.02 : 0.015, h: anchor.h })),
      ],
      ["--gp-ansi-red", dangerRgb],
      ["--gp-ansi-green", okRgb],
      ["--gp-ansi-yellow", warnRgb],
      ["--gp-ansi-blue", infoRgb],
      ["--gp-ansi-magenta", keywordRgb],
      ["--gp-ansi-cyan", typeRgb],
      [
        "--gp-ansi-white",
        oklchToRgb(clampToGamut({ l: surfaceDark ? 0.9 : 0.5, c: 0.015, h: anchor.h })),
      ],
    ];

    const normalResolved = new Map<AnsiKey, Rgb>();
    for (const [key, fallbackRgb] of normalSeeds) {
      const override = ansiOverrides.get(key);
      normalResolved.set(key, guard(key, override ?? fallbackRgb, terminalBg, TEXT_MIN, override !== undefined));
    }

    const sameRgb = (a: Rgb, b: Rgb): boolean => a[0] === b[0] && a[1] === b[1] && a[2] === b[2];
    const shiftBright = (normalRgb: Rgb, lDelta: number, cDelta: number): Rgb => {
      const lch = rgbToOklch(normalRgb);
      const primary = oklchToRgb(
        clampToGamut({
          l: Math.min(0.97, Math.max(0.16, lch.l + lDelta)),
          c: Math.min(0.24, Math.max(0, lch.c + cDelta)),
          h: lch.h,
        }),
      );
      if (!sameRgb(primary, normalRgb)) return primary;
      // Fallback if the normal channel already sat at the lightness boundary.
      return oklchToRgb(
        clampToGamut({
          l: Math.min(0.97, Math.max(0.16, lch.l - lDelta)),
          c: Math.min(0.24, Math.max(0, lch.c + cDelta)),
          h: lch.h,
        }),
      );
    };

    const brightPairs: ReadonlyArray<readonly [AnsiKey, AnsiKey, number, number]> = [
      ["--gp-ansi-bright-black", "--gp-ansi-black", surfaceDark ? 0.1 : 0.22, 0.01],
      ["--gp-ansi-bright-red", "--gp-ansi-red", surfaceDark ? 0.07 : -0.07, 0.03],
      ["--gp-ansi-bright-green", "--gp-ansi-green", surfaceDark ? 0.07 : -0.07, 0.03],
      ["--gp-ansi-bright-yellow", "--gp-ansi-yellow", surfaceDark ? 0.07 : -0.07, 0.03],
      ["--gp-ansi-bright-blue", "--gp-ansi-blue", surfaceDark ? 0.07 : -0.07, 0.03],
      ["--gp-ansi-bright-magenta", "--gp-ansi-magenta", surfaceDark ? 0.07 : -0.07, 0.03],
      ["--gp-ansi-bright-cyan", "--gp-ansi-cyan", surfaceDark ? 0.07 : -0.07, 0.03],
      ["--gp-ansi-bright-white", "--gp-ansi-white", surfaceDark ? 0.07 : -0.14, -0.01],
    ];

    for (const [brightKey, normalKey, lDelta, cDelta] of brightPairs) {
      const override = ansiOverrides.get(brightKey);
      const normalRgb = normalResolved.get(normalKey)!;
      const requested = override ?? shiftBright(normalRgb, lDelta, cDelta);
      guard(brightKey, requested, terminalBg, TEXT_MIN, override !== undefined);
    }
  }

  if (failures.length > 0) return { ok: false, failures };

  // Every key is set above; a missing one is a bug in this function, not input.
  const pick = (key: TokenKey): string => {
    const rgb = resolved.get(key);
    if (!rgb) throw new Error(`deriveTokens did not produce ${key}`);
    return formatTriplet(rgb);
  };
  const tokens: Record<TokenKey, string> = {
    "--c-bg": pick("--c-bg"),
    "--c-surface": pick("--c-surface"),
    "--c-surface-hover": pick("--c-surface-hover"),
    "--c-border": pick("--c-border"),
    "--c-text": pick("--c-text"),
    "--c-text-muted": pick("--c-text-muted"),
    "--c-text-faint": pick("--c-text-faint"),
    "--c-accent": pick("--c-accent"),
    "--c-on-accent": pick("--c-on-accent"),
    "--c-ok": pick("--c-ok"),
    "--c-on-ok": pick("--c-on-ok"),
    "--c-warn": pick("--c-warn"),
    "--c-on-warn": pick("--c-on-warn"),
    "--c-danger": pick("--c-danger"),
    "--c-on-danger": pick("--c-on-danger"),
    "--c-info": pick("--c-info"),
    "--c-on-info": pick("--c-on-info"),
    "--c-unknown": pick("--c-unknown"),
    "--c-on-unknown": pick("--c-on-unknown"),
  };
  const pickSyntax = (key: SyntaxKey): string => {
    const rgb = resolved.get(key);
    if (!rgb) throw new Error(`deriveTokens did not produce ${key}`);
    return `rgb(${formatTriplet(rgb)})`;
  };
  const syntax: Record<SyntaxKey, string> = {
    "--c-syntax-keyword": pickSyntax("--c-syntax-keyword"),
    "--c-syntax-type": pickSyntax("--c-syntax-type"),
    "--c-syntax-string": pickSyntax("--c-syntax-string"),
    "--c-syntax-number": pickSyntax("--c-syntax-number"),
    "--c-syntax-function": pickSyntax("--c-syntax-function"),
    "--c-syntax-operator": pickSyntax("--c-syntax-operator"),
    "--c-syntax-attribute": pickSyntax("--c-syntax-attribute"),
    "--c-syntax-property": pickSyntax("--c-syntax-property"),
    "--c-syntax-regex": pickSyntax("--c-syntax-regex"),
    "--c-syntax-variable": pickSyntax("--c-syntax-variable"),
    "--c-syntax-punctuation": pickSyntax("--c-syntax-punctuation"),
  };
  const pickAnsi = (key: AnsiKey): string => {
    const rgb = resolved.get(key);
    if (!rgb) throw new Error(`deriveTokens did not produce ${key}`);
    return formatHex(rgb);
  };
  const ansi: Record<AnsiKey, string> = {
    "--gp-ansi-black": pickAnsi("--gp-ansi-black"),
    "--gp-ansi-red": pickAnsi("--gp-ansi-red"),
    "--gp-ansi-green": pickAnsi("--gp-ansi-green"),
    "--gp-ansi-yellow": pickAnsi("--gp-ansi-yellow"),
    "--gp-ansi-blue": pickAnsi("--gp-ansi-blue"),
    "--gp-ansi-magenta": pickAnsi("--gp-ansi-magenta"),
    "--gp-ansi-cyan": pickAnsi("--gp-ansi-cyan"),
    "--gp-ansi-white": pickAnsi("--gp-ansi-white"),
    "--gp-ansi-bright-black": pickAnsi("--gp-ansi-bright-black"),
    "--gp-ansi-bright-red": pickAnsi("--gp-ansi-bright-red"),
    "--gp-ansi-bright-green": pickAnsi("--gp-ansi-bright-green"),
    "--gp-ansi-bright-yellow": pickAnsi("--gp-ansi-bright-yellow"),
    "--gp-ansi-bright-blue": pickAnsi("--gp-ansi-bright-blue"),
    "--gp-ansi-bright-magenta": pickAnsi("--gp-ansi-bright-magenta"),
    "--gp-ansi-bright-cyan": pickAnsi("--gp-ansi-bright-cyan"),
    "--gp-ansi-bright-white": pickAnsi("--gp-ansi-bright-white"),
  };
  return { ok: true, tokens, syntax, ansi, report };
}
