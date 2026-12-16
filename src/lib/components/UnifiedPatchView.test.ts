import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import UnifiedPatchView from "./UnifiedPatchView.svelte";
import HunkImpactStrip from "./HunkImpactStrip.svelte";
import HunkImpactDrawer from "./HunkImpactDrawer.svelte";
import type { CodeintelHunkImpactItem } from "../codeintel/types";

const source = readFileSync(new URL("./UnifiedPatchView.svelte", import.meta.url), "utf8");

function buildLargePatch(lines: number): string {
  const header = `diff --git a/big.ts b/big.ts\n--- a/big.ts\n+++ b/big.ts\n@@ -1,1 +1,${lines} @@\n`;
  const body = Array.from({ length: lines }, (_, i) => `+const line${i + 1} = ${i + 1};`).join("\n");
  return `${header}${body}`;
}

describe("UnifiedPatchView", () => {
  it("caps initial rendered lines and uses chunked expansion instead of unbounded rendering", () => {
    expect(source).not.toContain("Number.MAX_SAFE_INTEGER");
    expect(source).toContain("LINE_CHUNK_SIZE = 400");
    expect(source).toContain("MAX_RENDERED_LINES_PER_FILE = 2000");

    const { body } = render(UnifiedPatchView, {
      props: { patch: buildLargePatch(900) },
    });
    expect(body).toContain("Showing first 400 of 900 lines in big.ts");
    expect(body).toContain("Show 400 more");
    expect(body).not.toContain("const line401");
  });

  it("exposes hunkExtras and hunkDrawer snippet hooks on hunk headers", () => {
    expect(source).toContain("hunkExtras?: Snippet");
    expect(source).toContain("hunkDrawer?: Snippet");
    expect(source).toContain('data-testid="unified-hunk-header"');
  });

  it("renders per-hunk callers, affected tests, test_signal, and expanded drawer via HunkImpactStrip/Drawer", () => {
    const attributedItem: CodeintelHunkImpactItem = {
      file_path: "src/lib/auth/session.ts",
      start_line: 42,
      end_line: 59,
      complete: true,
      seeds: [
        {
          qualified_name: "src/lib/auth/session.ts::validateSessionToken",
          file_path: "src/lib/auth/session.ts",
          start_line: 40,
          end_line: 65,
          changed_lines: 6,
          deletion_only: false,
        },
      ],
      direct_callers: 6,
      impacted_count: 14,
      impacted: [
        { qualified_name: "src/lib/middleware.ts::verifyRequest", file_path: "src/lib/middleware.ts", distance: 1 },
        { qualified_name: "src/lib/routes.ts::handleLogin", file_path: "src/lib/routes.ts", distance: 2 },
      ],
      affected_tests: [
        { path: "tests/auth/session.test.ts", distance: 1 },
        { path: "tests/api/middleware.test.ts", distance: 2 },
      ],
      test_signal: "stale",
      modules: [
        { path: "src/lib/auth", files: 1, symbols: 2, nearest_distance: 0, changed: true, test_signal: "stale" },
      ],
      unattributed: [],
      refusals: [],
    };

    const strip = render(HunkImpactStrip, { props: { item: attributedItem } }).body;
    expect(strip).toContain("validateSessionToken");
    expect(strip).toContain("6 callers");
    expect(strip).toContain("2 tests");
    expect(strip).toContain("tests: stale");

    const drawer = render(HunkImpactDrawer, { props: { item: attributedItem, expanded: true } }).body;
    expect(drawer).toContain("Inbound blast · 2 hops");
    expect(drawer).toContain("verifyRequest");
    expect(drawer).toContain("handleLogin");
    expect(drawer).toContain("Affected tests · 2");
    expect(drawer).toContain("tests/auth/session.test.ts");
    expect(drawer).toContain("(hop 1)");
  });

  it("renders exact UnattributedReason badge and amber lower-bound callout instead of an unqualified zero", () => {
    const unattributedItem: CodeintelHunkImpactItem = {
      file_path: "src/lib/auth/session.ts",
      start_line: 116,
      end_line: 124,
      complete: false,
      seeds: [],
      direct_callers: 0,
      impacted_count: 0,
      impacted: [],
      affected_tests: [],
      test_signal: "unavailable",
      modules: [],
      unattributed: [
        {
          path: "src/lib/auth/session.ts",
          start_line: 116,
          end_line: 124,
          reason_kind: "outside_every_symbol",
          reason: "outside every indexed symbol",
          nearest_symbol: "src/lib/auth/session.ts::parseHeader",
          lines_away: 4,
        },
      ],
      refusals: [],
    };

    const strip = render(HunkImpactStrip, { props: { item: unattributedItem } }).body;
    expect(strip).toContain("Unattributed: outside indexed symbol");
    expect(strip).not.toContain("0 callers");

    const slimCallout = render(HunkImpactDrawer, { props: { item: unattributedItem, expanded: false } }).body;
    expect(slimCallout).toContain('data-testid="hunk-impact-unattributed-callout"');
    expect(slimCallout).toContain("Lines 116-124 fell outside indexed symbols (nearest: parseHeader, 4 lines away) — impact is a lower bound.");
  });
});
