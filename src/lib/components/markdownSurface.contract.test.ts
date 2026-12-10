import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  isMarkdownSurfacePreset,
  MARKDOWN_SURFACE_PRESET_NAMES,
  type MarkdownSurfacePreset,
} from "../files/markdownSurface";

/**
 * Static contract gate enforcing semantic `MarkdownSurface` usage across all
 * audited review, diagnostic, and AI components, preventing raw prose
 * regressions (`whitespace-pre-wrap` / `<pre>`), and verifying that the
 * streaming previewer never bypasses `MarkdownContent.svelte`.
 */
const SRC = fileURLToPath(new URL("../../", import.meta.url));

interface AuditedSurface {
  file: string;
  requiredPresets: MarkdownSurfacePreset[];
  forbiddenPatterns: RegExp[];
}

const AUDITED_SURFACES: AuditedSurface[] = [
  {
    file: "lib/components/github/PullRequestDetail.svelte",
    requiredPresets: ["pr-body"],
    forbiddenPatterns: [/whitespace-pre-wrap[^}]*\{detail\.body\}/],
  },
  {
    file: "lib/components/CommitDetails.svelte",
    requiredPresets: ["ai-analysis"],
    forbiddenPatterns: [/whitespace-pre-wrap[^}]*\{explanation\.text\}/],
  },
  {
    file: "lib/components/CoverageViewer.svelte",
    requiredPresets: ["ai-analysis"],
    forbiddenPatterns: [/whitespace-pre-wrap[^}]*\{aiGeneration\.text\}/],
  },
  {
    file: "lib/components/HealthPanel.svelte",
    requiredPresets: ["ai-analysis"],
    forbiddenPatterns: [/whitespace-pre-wrap[^}]*\{plan\.text\}/],
  },
  {
    file: "lib/components/AgentInbox.svelte",
    requiredPresets: ["agent-message"],
    forbiddenPatterns: [/<p\s+class="message-text">\{msg\.body\}<\/p>/],
  },
  {
    file: "lib/components/UnifiedPatchView.svelte",
    requiredPresets: ["review-comment"],
    forbiddenPatterns: [/whitespace-pre-wrap[^}]*\{c\.note\}/],
  },
  {
    file: "lib/components/DiffViewer.svelte",
    requiredPresets: ["review-comment"],
    forbiddenPatterns: [/whitespace-pre-wrap[^}]*\{comment\.note\}/],
  },
  {
    file: "lib/components/TaskRefine.svelte",
    requiredPresets: ["task-split"],
    forbiddenPatterns: [/<pre>\{part\.description\}<\/pre>/],
  },
  {
    file: "lib/components/mavi/MaviTimeline.svelte",
    requiredPresets: ["mavi-message", "mavi-stream", "mavi-thinking"],
    forbiddenPatterns: [
      /whitespace-pre-wrap[^}]*\{row\.item\.text\}/,
      /mavi-thinking-body[^>]*whitespace-pre-wrap/,
    ],
  },
];

describe("MarkdownSurface preset and boundary contract", () => {
  it("every audited component renders Markdown through MarkdownSurface with declared presets", () => {
    for (const entry of AUDITED_SURFACES) {
      const source = readFileSync(join(SRC, entry.file), "utf8");
      expect(source, `${entry.file} must import MarkdownSurface`).toMatch(
        /import\s+MarkdownSurface\s+from\s+["'][^"']*MarkdownSurface\.svelte["']/,
      );
      expect(source, `${entry.file} must render <MarkdownSurface>`).toContain("<MarkdownSurface");

      for (const preset of entry.requiredPresets) {
        expect(isMarkdownSurfacePreset(preset), `${preset} must be declared`).toBe(true);
        expect(source, `${entry.file} must reference preset "${preset}"`).toContain(`"${preset}"`);
      }

      for (const forbidden of entry.forbiddenPatterns) {
        expect(source, `${entry.file} must not render raw Markdown via ${forbidden}`).not.toMatch(forbidden);
      }
    }
  });

  it("keeps raw command logs in HealthPanel out of MarkdownSurface", () => {
    const healthPanel = readFileSync(join(SRC, "lib/components/HealthPanel.svelte"), "utf8");
    expect(healthPanel).toMatch(/font-mono[^}]*whitespace-pre-wrap[^}]*\{res\.detail\}/s);
    expect(healthPanel).not.toMatch(/<MarkdownSurface[^>]*source=\{res\.detail\}/);
  });

  it("MarkdownSurface routes streaming preview through MarkdownContent and canonical settled content through MarkdownBody", () => {
    const surface = readFileSync(join(SRC, "lib/components/MarkdownSurface.svelte"), "utf8");
    expect(surface).not.toContain("{@html");
    expect(surface).toContain("import MarkdownBody from");
    expect(surface).toContain("import MarkdownContent from");
    expect(surface).toContain("shouldUseStreamingPreview(preset, streaming)");
    expect(surface).toContain("renderStreamingMarkdownPreview(text)");
    expect(surface).toContain("<MarkdownContent html={streamPreviewHtml}");
    expect(surface).toContain("<MarkdownBody source={text} fallbackHtml={handoffHtml}");
  });

  it("every declared MarkdownSurface preset has a centralized rule in src/app.css", () => {
    const css = readFileSync(join(SRC, "app.css"), "utf8");
    for (const preset of MARKDOWN_SURFACE_PRESET_NAMES) {
      expect(css, `src/app.css must style [data-preset="${preset}"]`).toContain(
        `.gp-md-surface[data-preset="${preset}"]`,
      );
    }
  });
});
