import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Every audited Markdown / LLM prose surface in Waylode must render through
 * `MarkdownBody.svelte` (which in turn routes exclusively through
 * `MarkdownContent.svelte` and `cmd_markdown_render`).
 *
 * This contract test fails CI if any migrated component drops its
 * `MarkdownBody` import or reverts to rendering its Markdown fields inside
 * plain-text `whitespace-pre-wrap` or `<pre>` containers.
 */
const SRC = fileURLToPath(new URL("../../", import.meta.url));

interface AuditedSurface {
  path: string;
  fields: string[];
}

const AUDITED_SURFACES: AuditedSurface[] = [
  {
    path: "lib/components/github/PullRequestDetail.svelte",
    fields: ["detail.body"],
  },
  {
    path: "lib/components/CommitDetails.svelte",
    fields: ["details.body", "explanation.text"],
  },
  {
    path: "lib/components/CoverageViewer.svelte",
    fields: ["aiGeneration.text"],
  },
  {
    path: "lib/components/HealthPanel.svelte",
    fields: ["plan.text"],
  },
  {
    path: "lib/components/AgentInbox.svelte",
    fields: ["msg.body"],
  },
  {
    path: "lib/components/UnifiedPatchView.svelte",
    fields: ["c.note"],
  },
  {
    // The diff viewer's review comments are listed by the drawer it mounts
    // (and the Mavi review workspace mounts the same one).
    path: "lib/components/ReviewCommentsDrawer.svelte",
    fields: ["comment.note"],
  },
  {
    path: "lib/components/TaskRefine.svelte",
    fields: ["part.description"],
  },
  {
    path: "lib/components/mavi/MaviTimeline.svelte",
    fields: ["context.text", "parts.body", "row.item.text"],
  },
];

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

describe("audited Markdown surfaces route through MarkdownBody", () => {
  for (const surface of AUDITED_SURFACES) {
    it(`${surface.path} imports MarkdownBody and renders ${surface.fields.join(", ")} through it`, () => {
      const text = readFileSync(join(SRC, surface.path), "utf8");

      expect(text, `${surface.path} must import MarkdownBody`).toMatch(
        /import\s+MarkdownBody\s+from\s+["'][^"']*MarkdownBody\.svelte["']/,
      );

      for (const field of surface.fields) {
        const escaped = escapeRegExp(field);

        // Must bind the field into a <MarkdownBody ... source={field} ...> element.
        const markdownBodyUsage = new RegExp(
          `<MarkdownBody\\b[^>]*\\bsource=\\{\\s*${escaped}\\s*\\}`,
          "s",
        );
        expect(
          text,
          `${surface.path} must pass ${field} to <MarkdownBody source={${field}} />`,
        ).toMatch(markdownBodyUsage);

        // Must not interpolate the field directly inside a whitespace-pre-wrap element.
        const preWrapInterpolation = new RegExp(
          `<[a-zA-Z][\\w-]*\\b[^>]*whitespace-pre-wrap[^>]*>[^<]*\\{\\s*${escaped}\\s*\\}`,
          "s",
        );
        expect(
          text,
          `${surface.path} must not render ${field} inside a whitespace-pre-wrap container`,
        ).not.toMatch(preWrapInterpolation);

        // Must not interpolate the field directly inside a <pre> element.
        const preTagInterpolation = new RegExp(
          `<pre\\b[^>]*>[^<]*\\{\\s*${escaped}\\s*\\}`,
          "s",
        );
        expect(
          text,
          `${surface.path} must not render ${field} inside a <pre> element`,
        ).not.toMatch(preTagInterpolation);
      }
    });
  }

  it("MaviTimeline passes streaming prop to MarkdownBody and preserves the blinking caret", () => {
    const text = readFileSync(join(SRC, "lib/components/mavi/MaviTimeline.svelte"), "utf8");
    expect(text).toMatch(/<MarkdownBody\b[^>]*\bstreaming=/s);
    expect(text).toContain("mavi-caret");
  });

  it("HealthPanel keeps terminal stderr details as plain-text whitespace-pre-wrap", () => {
    const text = readFileSync(join(SRC, "lib/components/HealthPanel.svelte"), "utf8");
    expect(text).toMatch(/whitespace-pre-wrap[^>]*>\s*\{res\.detail\}/s);
  });
});
