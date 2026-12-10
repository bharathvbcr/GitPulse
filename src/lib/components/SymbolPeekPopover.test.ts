import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SymbolPeekPopover from "./SymbolPeekPopover.svelte";
import type { SymbolDefinitionResult } from "../codeintel/inlineNavigation";

const source = readFileSync(new URL("./SymbolPeekPopover.svelte", import.meta.url), "utf8");

describe("SymbolPeekPopover", () => {
  it("uses portal, popover action, and popoverExit transition", () => {
    expect(source).toContain('use:portal={"body"}');
    expect(source).toContain("use:popover={popoverOptions}");
    expect(source).toContain("out:popoverExit");
    expect(source).toContain("buildDevmap");
    expect(source).toContain("refreshDevmap");
  });

  it("renders a resolved definition with kind badge, line range, snippet, stale banner, and Open in Code", () => {
    const result: SymbolDefinitionResult = {
      status: "resolved",
      symbolName: "resolveSymbolDefinition",
      filePath: "src/lib/codeintel/inlineNavigation.ts",
      line: 167,
      endLine: 198,
      kind: "function",
      sourceSpan: "export async function resolveSymbolDefinition(\n  repoPath: string,\n) {",
      sourceUnavailableReason: null,
      sourceSpanOmittedBytes: 0,
      sourceFreshness: {
        fresh: false,
        reason: "DevMap index is behind working tree",
      },
    };

    const { body } = render(SymbolPeekPopover, {
      props: {
        open: true,
        repoPath: "/repo",
        symbolName: "resolveSymbolDefinition",
        anchor: { kind: "point", x: 100, y: 120 },
        loading: false,
        result,
        onClose: () => {},
        onOpenInCode: () => {},
      },
    });

    expect(body).toContain('data-testid="symbol-peek-popover"');
    expect(body).toContain('data-testid="symbol-peek-kind"');
    expect(body).toContain("fn");
    expect(body).toContain("resolveSymbolDefinition");
    expect(body).toContain("src/lib/codeintel/inlineNavigation.ts:167-198");
    expect(body).toContain('data-testid="symbol-peek-open-in-code"');
    expect(body).toContain("Open in Code");
    expect(body).toContain('data-testid="symbol-peek-stale-banner"');
    expect(body).toContain("DevMap index is behind working tree");
    expect(body).toContain('data-testid="symbol-peek-refresh-devmap"');
    expect(body).toContain("Refresh DevMap");
    expect(body).toContain('data-testid="symbol-peek-snippet"');
    expect(body).toContain("167");
    expect(body).toContain("168");
  });

  it("renders backend unavailable reason with Build DevMap button", () => {
    const result: SymbolDefinitionResult = {
      status: "unavailable",
      symbolName: "resolveSymbolDefinition",
      reason: "DevMap store not found; run `devmap build` first.",
      sourceFreshness: { fresh: null, reason: "no index" },
    };

    const { body } = render(SymbolPeekPopover, {
      props: {
        open: true,
        repoPath: "/repo",
        symbolName: "resolveSymbolDefinition",
        anchor: { kind: "point", x: 100, y: 120 },
        loading: false,
        result,
        onClose: () => {},
        onOpenInCode: () => {},
      },
    });

    expect(body).toContain('data-testid="symbol-peek-unavailable"');
    expect(body).toContain("DevMap store not found; run `devmap build` first.");
    expect(body).toContain('data-testid="symbol-peek-build-devmap"');
    expect(body).toContain("Build DevMap");
    expect(body).not.toContain('data-testid="symbol-peek-open-in-code"');
  });

  it("renders source_unavailable_reason when source_span is empty while keeping Open in Code enabled", () => {
    const result: SymbolDefinitionResult = {
      status: "resolved",
      symbolName: "deletedHelper",
      filePath: "src/deleted.ts",
      line: 12,
      endLine: 20,
      kind: "function",
      sourceSpan: "",
      sourceUnavailableReason: "file was removed in the working tree",
      sourceSpanOmittedBytes: 0,
      sourceFreshness: { fresh: true },
    };

    const { body } = render(SymbolPeekPopover, {
      props: {
        open: true,
        repoPath: "/repo",
        symbolName: "deletedHelper",
        anchor: { kind: "point", x: 100, y: 120 },
        loading: false,
        result,
        onClose: () => {},
        onOpenInCode: () => {},
      },
    });

    expect(body).toContain('data-testid="symbol-peek-empty-span"');
    expect(body).toContain("file was removed in the working tree");
    expect(body).toContain('data-testid="symbol-peek-open-in-code"');
  });
});
