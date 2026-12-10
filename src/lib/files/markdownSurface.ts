/**
 * Semantic surface presets for {@link MarkdownSurface}.
 *
 * Each Waylode surface declares what kind of Markdown it displays instead of
 * repeating ad-hoc Tailwind utility strings (`whitespace-pre-wrap`,
 * `max-h-48`, `leading-relaxed`). Layout rules live once in `src/app.css`
 * keyed by `data-preset`, while this module owns the typed contract and
 * default affordances (framed chrome, Rendered/Raw toggle, Copy Markdown, and
 * live streaming preview eligibility).
 */

export const MARKDOWN_SURFACE_PRESET_NAMES = [
  "pr-body",
  "ai-analysis",
  "review-comment",
  "agent-message",
  "task-split",
  "mavi-message",
  "mavi-thinking",
  "mavi-stream",
] as const;

export type MarkdownSurfacePreset = (typeof MARKDOWN_SURFACE_PRESET_NAMES)[number];

export interface MarkdownSurfacePresetConfig {
  /** Whether the surface renders a subtle framed container with top bar by default. */
  framed: boolean;
  /** Whether the surface exposes Rendered/Raw and Copy Markdown controls by default. */
  showControls: boolean;
  /** Default header label when controls are shown and the caller does not pass one. */
  defaultLabel: string;
  /** Whether client-side streaming preview may run when `streaming={true}`. */
  allowStreamingPreview: boolean;
}

export const MARKDOWN_SURFACE_PRESETS: Record<MarkdownSurfacePreset, MarkdownSurfacePresetConfig> = {
  "pr-body": {
    framed: true,
    showControls: true,
    defaultLabel: "Description",
    allowStreamingPreview: false,
  },
  "ai-analysis": {
    framed: true,
    showControls: true,
    defaultLabel: "Analysis",
    allowStreamingPreview: false,
  },
  "review-comment": {
    framed: false,
    showControls: false,
    defaultLabel: "",
    allowStreamingPreview: false,
  },
  "agent-message": {
    framed: false,
    showControls: false,
    defaultLabel: "",
    allowStreamingPreview: false,
  },
  "task-split": {
    framed: false,
    showControls: false,
    defaultLabel: "",
    allowStreamingPreview: false,
  },
  "mavi-message": {
    framed: false,
    showControls: true,
    defaultLabel: "",
    allowStreamingPreview: false,
  },
  "mavi-thinking": {
    framed: false,
    showControls: false,
    defaultLabel: "",
    allowStreamingPreview: false,
  },
  "mavi-stream": {
    framed: true,
    showControls: true,
    defaultLabel: "Live preview",
    allowStreamingPreview: true,
  },
};

const PRESET_SET = new Set<string>(MARKDOWN_SURFACE_PRESET_NAMES);

/** Type guard verifying a runtime string is a declared MarkdownSurface preset. */
export function isMarkdownSurfacePreset(value: string): value is MarkdownSurfacePreset {
  return PRESET_SET.has(value);
}

/** Returns the static configuration for a surface preset. */
export function getMarkdownSurfacePresetConfig(preset: MarkdownSurfacePreset): MarkdownSurfacePresetConfig {
  return MARKDOWN_SURFACE_PRESETS[preset];
}

/**
 * Only the dedicated `mavi-stream` preset may render via the client-side
 * previewer, and only while `streaming` is actively true. Settled turns and
 * every other surface always render through canonical Rust MarkDev.
 */
export function shouldUseStreamingPreview(preset: MarkdownSurfacePreset, streaming: boolean): boolean {
  return streaming && MARKDOWN_SURFACE_PRESETS[preset].allowStreamingPreview;
}
