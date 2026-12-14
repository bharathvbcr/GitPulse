import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TokenizedCodeLine from "./TokenizedCodeLine.svelte";

describe("TokenizedCodeLine", () => {
  it("renders syntax tokens with exact character offsets and underlines interactive identifiers", () => {
    const lineText = "const total = computeScore(alpha);";
    const { body } = render(TokenizedCodeLine, {
      props: {
        lineText,
        language: "typescript",
        onSymbolClick: () => {},
      },
    });

    // Keyword, variable, and function token classes are applied.
    expect(body).toContain("text-syntax-keyword");
    expect(body).toContain("text-syntax-variable");
    expect(body).toContain("text-syntax-function");
    // "const " is 6 chars, so "total" starts at offset 6.
    expect(body).toContain('data-token-offset="6"');
    // "const total = " is 14 chars, so "computeScore" starts at offset 14.
    expect(body).toContain('data-token-offset="14"');
    // Interactive identifiers receive hover underline styling.
    expect(body).toContain("hover:underline");
  });

  it("omits interactive underline styling when no click or hover handler is passed", () => {
    const lineText = "const total = 1;";
    const { body } = render(TokenizedCodeLine, {
      props: {
        lineText,
        language: "typescript",
      },
    });

    expect(body).not.toContain("hover:underline");
  });
});
