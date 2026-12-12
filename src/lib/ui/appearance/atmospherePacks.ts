/**
 * Curated on-demand multi-phase (`waylode-theme/2`) atmosphere packs and
 * Tauri IPC download client (`fetch_atmosphere_pack`).
 *
 * High-resolution raster stills are never bundled inside the desktop installer.
 * When a user downloads a pack, the audited Rust command fetches and verifies
 * SHA-256 digests and SPDX licenses before `wallpaperStore.ts` caches the
 * verified blobs in IndexedDB as `blob:` URLs. When offline or uncached, each
 * pack degrades gracefully to deterministic static procedural SVG scenes.
 */
import { invoke } from "../../ipc/invoke";
import {
  THEME_SCHEMA_V2_ID,
  validateTheme,
  type AllowedSpdxLicense,
  type DiurnalPhase,
  type GitPulseTheme,
  type ThemeCategory,
  type ThemeFestiveWindow,
  type ThemePhases,
  type ThemeProvenance,
} from "./themeSchema";
import { savePackAssets, type PackAssetInput } from "./wallpaperStore";

export interface AtmospherePack {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly category: ThemeCategory;
  readonly featured: boolean;
  readonly estimatedSizeLabel: string;
  readonly festiveWindow?: ThemeFestiveWindow;
  readonly provenance: ThemeProvenance;
  readonly theme: GitPulseTheme;
}

export interface RustPackProvenance {
  readonly author: string;
  readonly license: string;
  readonly sourceUrl: string;
  readonly sha256: string;
}

export interface RustVerifiedPackAsset {
  readonly phase: DiurnalPhase;
  readonly assetId: string;
  readonly mimeType: string;
  readonly sha256: string;
  readonly bytesBase64: string;
  readonly byteSize: number;
  readonly width: number;
  readonly height: number;
  readonly provenance: RustPackProvenance;
}

export interface AtmospherePackPayload {
  readonly packId: string;
  readonly name: string;
  readonly category: string;
  readonly license: string;
  readonly author: string;
  readonly sourceUrl: string;
  readonly fromCache: boolean;
  readonly verified: boolean;
  readonly totalBytes: number;
  readonly assets: readonly RustVerifiedPackAsset[];
}

interface PackSeed {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly category: ThemeCategory;
  readonly featured: boolean;
  readonly estimatedSizeLabel: string;
  readonly festiveWindow?: ThemeFestiveWindow;
  readonly provenance: ThemeProvenance;
  readonly phases: ThemePhases;
}

const PACK_SEEDS: readonly PackSeed[] = [
  {
    id: "pacific-coast",
    label: "Pacific Coast",
    description: "Misty sea stacks, pine cliffs, and slate ocean waters across four solar phases.",
    category: "diurnal",
    featured: true,
    estimatedSizeLabel: "2.4 MB",
    provenance: {
      author: "Waylode Atmosphere Archive",
      license: "CC0-1.0",
      sourceUrl: "https://packs.waylode.dev/packs/pacific-coast",
    },
    phases: {
      dawn: {
        appearance: "dark",
        colors: { base: "#121521", accent: "#f29cb8", contrast: 0.58 },
        field: { hues: ["#4c3556", "#29486d", "#6d4261", "#1d3557"], gain: 0.65 },
        backdropRef: "pack:pacific-coast/dawn",
      },
      day: {
        appearance: "light",
        colors: { base: "#f0f5f9", accent: "#0369a1", contrast: 0.62 },
        field: { hues: ["#7dd3fc", "#38bdf8", "#93c5fd", "#67e8f9"], gain: 0.45 },
        backdropRef: "pack:pacific-coast/day",
      },
      dusk: {
        appearance: "dark",
        colors: { base: "#13111c", accent: "#f59e0b", contrast: 0.58 },
        field: { hues: ["#7c2d12", "#312e81", "#9a3412", "#1e3a8a"], gain: 0.65 },
        backdropRef: "pack:pacific-coast/dusk",
      },
      night: {
        appearance: "dark",
        colors: { base: "#0a0f18", accent: "#38bdf8", contrast: 0.6 },
        field: { hues: ["#0c4a6e", "#1e3a8a", "#0f172a", "#0369a1"], gain: 0.6 },
        backdropRef: "pack:pacific-coast/night",
      },
    },
  },
  {
    id: "kyoto-seasons",
    label: "Kyoto Seasons",
    description: "Sakura morning mist, sunlit temple gardens, golden pagoda dusk, and midnight blossoms.",
    category: "seasonal",
    featured: true,
    estimatedSizeLabel: "2.4 MB",
    provenance: {
      author: "Waylode Atmosphere Archive",
      license: "CC0-1.0",
      sourceUrl: "https://packs.waylode.dev/packs/kyoto-seasons",
    },
    phases: {
      dawn: {
        appearance: "dark",
        colors: { base: "#18131b", accent: "#f472b6", contrast: 0.58 },
        field: { hues: ["#831843", "#4c1d95", "#9d174d", "#3730a3"], gain: 0.6 },
        backdropRef: "pack:kyoto-seasons/dawn",
      },
      day: {
        appearance: "light",
        colors: { base: "#faf4f2", accent: "#be185d", contrast: 0.62 },
        field: { hues: ["#fbcfe8", "#fed7aa", "#fda4af", "#fde68a"], gain: 0.4 },
        backdropRef: "pack:kyoto-seasons/day",
      },
      dusk: {
        appearance: "dark",
        colors: { base: "#17111a", accent: "#fb923c", contrast: 0.58 },
        field: { hues: ["#9a3412", "#581c87", "#7c2d12", "#3b0764"], gain: 0.65 },
        backdropRef: "pack:kyoto-seasons/dusk",
      },
      night: {
        appearance: "dark",
        colors: { base: "#0e0c18", accent: "#c084fc", contrast: 0.6 },
        field: { hues: ["#3b0764", "#1e1b4b", "#581c87", "#312e81"], gain: 0.55 },
        backdropRef: "pack:kyoto-seasons/night",
      },
    },
  },
  {
    id: "nordic-winter",
    label: "Nordic Winter",
    description: "Arctic fjord twilight, crisp snow-covered peaks, cobalt dusk, and aurora borealis night.",
    category: "seasonal",
    featured: true,
    estimatedSizeLabel: "2.0 MB",
    provenance: {
      author: "Waylode Atmosphere Archive",
      license: "CC0-1.0",
      sourceUrl: "https://packs.waylode.dev/packs/nordic-winter",
    },
    phases: {
      dawn: {
        appearance: "dark",
        colors: { base: "#0d1624", accent: "#7dd3fc", contrast: 0.58 },
        field: { hues: ["#0c4a6e", "#1d4ed8", "#155e75", "#1e40af"], gain: 0.65 },
        backdropRef: "pack:nordic-winter/dawn",
      },
      day: {
        appearance: "light",
        colors: { base: "#f2f7fb", accent: "#0284c7", contrast: 0.64 },
        field: { hues: ["#bae6fd", "#a5f3fc", "#bfdbfe", "#99f6e4"], gain: 0.42 },
        backdropRef: "pack:nordic-winter/day",
      },
      dusk: {
        appearance: "dark",
        colors: { base: "#0c1326", accent: "#60a5fa", contrast: 0.58 },
        field: { hues: ["#1e3a8a", "#312e81", "#0c4a6e", "#1e40af"], gain: 0.65 },
        backdropRef: "pack:nordic-winter/dusk",
      },
      night: {
        appearance: "dark",
        colors: { base: "#07131a", accent: "#34d399", contrast: 0.6 },
        field: { hues: ["#065f46", "#0e7490", "#047857", "#155e75"], gain: 0.65 },
        backdropRef: "pack:nordic-winter/night",
      },
    },
  },
  {
    id: "solstice-lanterns",
    label: "Solstice Lanterns",
    description: "Warm courtyard eaves, festival lanterns, glowing twilight streets, and midnight reflections.",
    category: "festive",
    featured: true,
    estimatedSizeLabel: "2.4 MB",
    festiveWindow: { startMonth: 12, startDay: 15, endMonth: 1, endDay: 5 },
    provenance: {
      author: "Waylode Atmosphere Archive",
      license: "CC0-1.0",
      sourceUrl: "https://packs.waylode.dev/packs/solstice-lanterns",
    },
    phases: {
      dawn: {
        appearance: "dark",
        colors: { base: "#1a130f", accent: "#fbbf24", contrast: 0.58 },
        field: { hues: ["#78350f", "#7c2d12", "#451a03", "#92400e"], gain: 0.6 },
        backdropRef: "pack:solstice-lanterns/dawn",
      },
      day: {
        appearance: "light",
        colors: { base: "#faf5ec", accent: "#b45309", contrast: 0.62 },
        field: { hues: ["#fde68a", "#fed7aa", "#fcd34d", "#fdba74"], gain: 0.4 },
        backdropRef: "pack:solstice-lanterns/day",
      },
      dusk: {
        appearance: "dark",
        colors: { base: "#180f12", accent: "#f97316", contrast: 0.58 },
        field: { hues: ["#9a3412", "#7f1d1d", "#7c2d12", "#581c87"], gain: 0.65 },
        backdropRef: "pack:solstice-lanterns/dusk",
      },
      night: {
        appearance: "dark",
        colors: { base: "#0d0c16", accent: "#fbbf24", contrast: 0.6 },
        field: { hues: ["#78350f", "#1e1b4b", "#92400e", "#312e81"], gain: 0.6 },
        backdropRef: "pack:solstice-lanterns/night",
      },
    },
  },
];

function validateSeed(seed: PackSeed): AtmospherePack {
  const checked = validateTheme({
    schema: THEME_SCHEMA_V2_ID,
    name: seed.label,
    appearance: seed.phases.night.appearance,
    colors: seed.phases.night.colors,
    field: seed.phases.night.field,
    category: seed.category,
    ...(seed.festiveWindow ? { festiveWindow: seed.festiveWindow } : {}),
    backdropRef: seed.phases.night.backdropRef,
    provenance: seed.provenance,
    phases: seed.phases,
  });
  if (!checked.ok) {
    throw new Error(`Invalid curated atmosphere pack ${seed.id}: ${checked.errors.map((e) => `${e.path} ${e.message}`).join("; ")}`);
  }
  return {
    id: seed.id,
    label: seed.label,
    description: seed.description,
    category: seed.category,
    featured: seed.featured,
    estimatedSizeLabel: seed.estimatedSizeLabel,
    ...(seed.festiveWindow ? { festiveWindow: seed.festiveWindow } : {}),
    provenance: seed.provenance,
    theme: checked.theme,
  };
}

/** Curated 4-phase atmosphere packs validated at module load through `validateTheme`. */
export const ATMOSPHERE_PACKS: readonly AtmospherePack[] = PACK_SEEDS.map(validateSeed);

export function atmospherePackById(id: string): AtmospherePack | undefined {
  return ATMOSPHERE_PACKS.find((pack) => pack.id === id);
}

/** Whether `date` falls within an inclusive `ThemeFestiveWindow` (handles year-wrap like Dec 15 – Jan 5). */
export function isWithinFestiveWindow(window: ThemeFestiveWindow, date: Date = new Date()): boolean {
  const month = date.getMonth() + 1;
  const day = date.getDate();
  const current = month * 100 + day;
  const start = window.startMonth * 100 + window.startDay;
  const end = window.endMonth * 100 + window.endDay;
  if (start <= end) return current >= start && current <= end;
  return current >= start || current <= end;
}

// --- Static deterministic procedural SVG fallbacks (offline / uncached) ------

const FALLBACK_PALETTES: Readonly<
  Record<string, Readonly<Record<DiurnalPhase, readonly [string, string, string, string]>>>
> = {
  "pacific-coast": {
    dawn: ["#23223b", "#644b6d", "#c77f94", "#1b2838"],
    day: ["#5d97c4", "#9bc5e2", "#d8ebf5", "#29465b"],
    dusk: ["#1c203e", "#5b3b5f", "#d8834a", "#141d2c"],
    night: ["#070b14", "#0e1d33", "#1d3857", "#060a12"],
  },
  "kyoto-seasons": {
    dawn: ["#2a1d31", "#714563", "#dfa5b8", "#231926"],
    day: ["#8cb6d9", "#d6e5f2", "#f6d7df", "#46353a"],
    dusk: ["#211936", "#6b3857", "#e38c52", "#1b1423"],
    night: ["#0c0a18", "#1f1936", "#422c4f", "#090812"],
  },
  "nordic-winter": {
    dawn: ["#14243a", "#3a5b82", "#9ec5e3", "#0f1c2e"],
    day: ["#6da5d4", "#b4d5ee", "#e8f3fa", "#34506a"],
    dusk: ["#101c38", "#274175", "#5f7eb5", "#0c1428"],
    night: ["#061119", "#0c2b35", "#29a38b", "#050d14"],
  },
  "solstice-lanterns": {
    dawn: ["#2a1c19", "#694132", "#d99762", "#1e1513"],
    day: ["#b98c66", "#e1c49f", "#f6e7cf", "#4e3929"],
    dusk: ["#1d1424", "#6e2e2a", "#e88836", "#170f17"],
    night: ["#0a0b17", "#1e1a30", "#c9852e", "#080912"],
  },
};

const fallbackCache = new Map<string, string>();

/**
 * Generates a deterministic static SVG `data:` URL for a pack phase.
 * Used as the offline fallback when a pack's raster stills are not yet cached.
 */
export function packFallbackBackdropUrl(packId: string, phase: DiurnalPhase): string {
  const key = `${packId}/${phase}`;
  const cached = fallbackCache.get(key);
  if (cached) return cached;
  const palette = FALLBACK_PALETTES[packId]?.[phase] ?? FALLBACK_PALETTES["pacific-coast"][phase];
  const [top, mid, horizon, silhouette] = palette;
  const isNight = phase === "night";
  const isDay = phase === "day";
  const stars = isNight
    ? `<g fill="#ffffff" fill-opacity="0.65"><circle cx="240" cy="140" r="1.6"/><circle cx="520" cy="90" r="1.2"/><circle cx="880" cy="170" r="1.8"/><circle cx="1190" cy="110" r="1.3"/><circle cx="1410" cy="200" r="1.5"/><circle cx="380" cy="240" r="1.1"/><circle cx="1020" cy="80" r="1.4"/></g>`
    : "";
  const orbY = phase === "day" ? 240 : phase === "dawn" ? 510 : phase === "dusk" ? 540 : 210;
  const orbX = phase === "dawn" ? 420 : phase === "dusk" ? 1180 : 820;
  const orbColor = isNight ? "#dbeafe" : isDay ? "#ffffff" : "#ffd699";
  const orbOpacity = isNight ? "0.45" : isDay ? "0.75" : "0.6";
  const svgMarkup =
    `<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="1000" viewBox="0 0 1600 1000" preserveAspectRatio="xMidYMid slice">` +
    `<defs>` +
    `<linearGradient id="sky" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${top}"/><stop offset="0.52" stop-color="${mid}"/><stop offset="1" stop-color="${horizon}"/></linearGradient>` +
    `<radialGradient id="orb" cx="50%" cy="50%" r="50%"><stop offset="0" stop-color="${orbColor}" stop-opacity="${orbOpacity}"/><stop offset="1" stop-color="${orbColor}" stop-opacity="0"/></radialGradient>` +
    `</defs>` +
    `<rect width="1600" height="1000" fill="url(#sky)"/>` +
    stars +
    `<circle cx="${orbX}" cy="${orbY}" r="260" fill="url(#orb)"/>` +
    `<path d="M0 680 Q320 560 660 640 T1320 600 L1600 650 L1600 1000 L0 1000 Z" fill="${silhouette}" fill-opacity="0.48"/>` +
    `<path d="M0 760 Q400 660 820 740 T1600 710 L1600 1000 L0 1000 Z" fill="${silhouette}" fill-opacity="0.82"/>` +
    `</svg>`;
  const url = `data:image/svg+xml,${encodeURIComponent(svgMarkup)}`;
  fallbackCache.set(key, url);
  return url;
}

/** Resolves a `pack:<id>/<phase>` ref to a fallback SVG data URL when offline/uncached. */
export function fallbackUrlForPackRef(backdropRef: string): string | null {
  const match = /^pack:([a-z0-9-]+)\/(dawn|day|dusk|night)$/.exec(backdropRef);
  if (!match) return null;
  return packFallbackBackdropUrl(match[1], match[2] as DiurnalPhase);
}

function decodeBase64(b64: string): Uint8Array {
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
  return out;
}

export type PackDownloadResult =
  | { readonly ok: true; readonly packId: string; readonly fromCache: boolean; readonly totalBytes: number }
  | { readonly ok: false; readonly reason: string };

/**
 * Downloads a verified atmosphere pack via the audited Tauri Rust command
 * `fetch_atmosphere_pack` and stores its SHA-256 + SPDX verified blobs in
 * `wallpaperStore.ts` for offline `blob:` URL rendering.
 */
export async function downloadAtmospherePack(packId: string): Promise<PackDownloadResult> {
  const pack = atmospherePackById(packId);
  if (!pack) return { ok: false, reason: `Unknown atmosphere pack “${packId}”.` };
  try {
    const payload = await invoke<AtmospherePackPayload>("fetch_atmosphere_pack", { packId });
    if (!payload.verified || payload.assets.length === 0) {
      return { ok: false, reason: "Pack verification failed in the backend." };
    }
    const inputs: PackAssetInput[] = payload.assets.map((asset) => ({
      assetId: asset.assetId,
      packId: payload.packId,
      packName: payload.name,
      phase: asset.phase,
      bytes: decodeBase64(asset.bytesBase64),
      mimeType: asset.mimeType,
      width: asset.width,
      height: asset.height,
      sha256: asset.sha256,
      provenance: {
        author: asset.provenance.author,
        license: asset.provenance.license as AllowedSpdxLicense,
        sourceUrl: asset.provenance.sourceUrl,
        sha256: asset.provenance.sha256,
      },
    }));
    const saved = await savePackAssets(inputs);
    if (!saved.ok) return { ok: false, reason: saved.reason };
    return {
      ok: true,
      packId: payload.packId,
      fromCache: payload.fromCache,
      totalBytes: payload.totalBytes,
    };
  } catch (error) {
    const reason = error instanceof Error && error.message ? error.message : String(error);
    return { ok: false, reason };
  }
}
