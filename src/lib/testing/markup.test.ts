import { describe, expect, it } from "vitest";
import { renderedText, withoutHtmlComments } from "./markup";

describe("withoutHtmlComments", () => {
  it("removes Svelte hydration markers and ordinary comments", () => {
    expect(withoutHtmlComments("<!--[--><button>x</button><!--]--><!---->")).toBe("<button>x</button>");
    expect(withoutHtmlComments("a<!-- one\ntwo -->b<!--c-->d")).toBe("abd");
  });

  it("ends each comment at the first closing marker after its opening one", () => {
    expect(withoutHtmlComments("<!-->x-->y")).toBe("y");
    expect(withoutHtmlComments("<!--a-->b-->c")).toBe("b-->c");
  });

  it("keeps an opening marker that is never closed, with the rest of the text", () => {
    expect(withoutHtmlComments("a<!--b")).toBe("a<!--b");
    expect(withoutHtmlComments("<!--a-->b<!--c")).toBe("b<!--c");
  });
});

describe("renderedText", () => {
  it("returns the text between tags, with comments removed first", () => {
    expect(renderedText('<span class="k">const</span> <!--x--><span>b = 3;</span>')).toBe("const b = 3;");
  });

  it("treats a run from a < to the next > as one tag and leaves <> alone", () => {
    expect(renderedText("<<x>y")).toBe("y");
    expect(renderedText("a<>b<i>c")).toBe("a<>bc");
    expect(renderedText("a<b")).toBe("a<b");
  });
});
