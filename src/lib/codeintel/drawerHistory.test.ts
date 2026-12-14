import { describe, expect, it } from "vitest";
import {
  canGoDrawerBack,
  canGoDrawerForward,
  currentDrawerLocation,
  emptyDrawerHistory,
  pushDrawerLocation,
  stepDrawerBack,
  stepDrawerForward,
} from "./drawerHistory";

describe("drawerHistory", () => {
  it("starts empty with back and forward disabled", () => {
    const h = emptyDrawerHistory();
    expect(currentDrawerLocation(h)).toBeNull();
    expect(canGoDrawerBack(h)).toBe(false);
    expect(canGoDrawerForward(h)).toBe(false);
    expect(stepDrawerBack(h)).toEqual(h);
    expect(stepDrawerForward(h)).toEqual(h);
  });

  it("pushes locations, deduplicates consecutive identical entries, and navigates back/forward", () => {
    let h = emptyDrawerHistory();
    h = pushDrawerLocation(h, { filePath: "src/a.ts", line: 10, targetRef: "abc", symbolName: "foo" });
    expect(currentDrawerLocation(h)?.filePath).toBe("src/a.ts");
    expect(canGoDrawerBack(h)).toBe(false);

    // Consecutive identical jump does not duplicate stack entry.
    h = pushDrawerLocation(h, { filePath: "src/a.ts", line: 10, targetRef: "abc", symbolName: "foo" });
    expect(h.entries).toHaveLength(1);

    // Second hop pushes onto stack.
    h = pushDrawerLocation(h, { filePath: "src/b.ts", line: 42, targetRef: "abc", symbolName: "bar" });
    expect(h.entries).toHaveLength(2);
    expect(canGoDrawerBack(h)).toBe(true);
    expect(canGoDrawerForward(h)).toBe(false);

    // Stepping back returns to src/a.ts and enables forward.
    h = stepDrawerBack(h);
    expect(currentDrawerLocation(h)?.filePath).toBe("src/a.ts");
    expect(canGoDrawerBack(h)).toBe(false);
    expect(canGoDrawerForward(h)).toBe(true);

    // Stepping forward returns to src/b.ts.
    h = stepDrawerForward(h);
    expect(currentDrawerLocation(h)?.filePath).toBe("src/b.ts");
    expect(canGoDrawerForward(h)).toBe(false);

    // Pushing a new branch after stepping back truncates the forward stack.
    h = stepDrawerBack(h);
    h = pushDrawerLocation(h, { filePath: "src/c.ts", line: 5, targetRef: "abc", symbolName: "baz" });
    expect(h.entries.map((e) => e.filePath)).toEqual(["src/a.ts", "src/c.ts"]);
    expect(canGoDrawerForward(h)).toBe(false);
  });
});
