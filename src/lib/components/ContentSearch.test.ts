import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";

describe("ContentSearch target size and row spacing", () => {
  const source = readFileSync(new URL("./ContentSearch.svelte", import.meta.url), "utf8");

  it("applies 24px minimum height (min-h-6) and vertical centering to file header and match buttons", () => {
    expect(source).toMatch(
      /<button[^>]*class="[^"]*\bflex\b[^"]*\bitems-center\b[^"]*\bmin-h-6\b[^"]*"[^>]*title="Open \{group\.path\}"/,
    );
    expect(source).toMatch(
      /<button[^>]*data-search-match[^>]*class="[^"]*\bflex\b[^"]*\bitems-center\b[^"]*\bmin-h-6\b[^"]*"/,
    );
  });

  it("separates stacked result buttons inside each file section with space-y-0.5", () => {
    expect(source).toContain('<section class="mb-2 space-y-0.5">');
  });
});
