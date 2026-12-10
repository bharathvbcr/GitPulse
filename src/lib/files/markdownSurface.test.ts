import { describe, expect, it } from "vitest";
import {
  getMarkdownSurfacePresetConfig,
  isMarkdownSurfacePreset,
  MARKDOWN_SURFACE_PRESET_NAMES,
  MARKDOWN_SURFACE_PRESETS,
  shouldUseStreamingPreview,
} from "./markdownSurface";

describe("markdownSurface presets", () => {
  it("declares all eight required semantic presets", () => {
    expect([...MARKDOWN_SURFACE_PRESET_NAMES]).toEqual([
      "pr-body",
      "ai-analysis",
      "review-comment",
      "agent-message",
      "task-split",
      "mavi-message",
      "mavi-thinking",
      "mavi-stream",
    ]);
    for (const preset of MARKDOWN_SURFACE_PRESET_NAMES) {
      expect(isMarkdownSurfacePreset(preset)).toBe(true);
      expect(getMarkdownSurfacePresetConfig(preset)).toBe(MARKDOWN_SURFACE_PRESETS[preset]);
    }
    expect(isMarkdownSurfacePreset("unknown-preset")).toBe(false);
    expect(isMarkdownSurfacePreset("")).toBe(false);
  });

  it("enables surface-level controls on long-form presets and keeps compact presets uncluttered", () => {
    expect(getMarkdownSurfacePresetConfig("pr-body").showControls).toBe(true);
    expect(getMarkdownSurfacePresetConfig("ai-analysis").showControls).toBe(true);
    expect(getMarkdownSurfacePresetConfig("mavi-message").showControls).toBe(true);
    expect(getMarkdownSurfacePresetConfig("mavi-stream").showControls).toBe(true);

    expect(getMarkdownSurfacePresetConfig("review-comment").showControls).toBe(false);
    expect(getMarkdownSurfacePresetConfig("agent-message").showControls).toBe(false);
    expect(getMarkdownSurfacePresetConfig("task-split").showControls).toBe(false);
    expect(getMarkdownSurfacePresetConfig("mavi-thinking").showControls).toBe(false);
  });

  it("allows client-side streaming preview exclusively for mavi-stream while streaming is true", () => {
    expect(shouldUseStreamingPreview("mavi-stream", true)).toBe(true);
    expect(shouldUseStreamingPreview("mavi-stream", false)).toBe(false);
    for (const preset of MARKDOWN_SURFACE_PRESET_NAMES) {
      if (preset === "mavi-stream") continue;
      expect(shouldUseStreamingPreview(preset, true)).toBe(false);
      expect(shouldUseStreamingPreview(preset, false)).toBe(false);
    }
  });
});
