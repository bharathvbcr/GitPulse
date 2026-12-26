// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { textOf, withoutComments } from "./markupText";

describe("markupText", () => {
  it("drops comments, also those over several lines, and nothing else", () => {
    expect(withoutComments("<p>a<!--[-->b<!--\nx\n-->c</p><!---->")).toBe("<p>abc</p>");
    expect(withoutComments("no comments --> here")).toBe("no comments --> here");
  });

  it("joins the text of neighbouring tags", () => {
    expect(textOf('<b class="k">class</b> <!-- > --><i>Main</i> {}')).toBe("class Main {}");
  });

  it("drops what is never closed", () => {
    expect(withoutComments("a<!-- b")).toBe("a");
    expect(textOf("a<b")).toBe("a");
  });
});
