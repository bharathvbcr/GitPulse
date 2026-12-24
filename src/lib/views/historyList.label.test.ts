// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { labelFor } from "./historyList";

describe("labelFor", () => {
  const held = { commitId: "a".repeat(40), label: "HEAD@{3}" };

  it("names the commit the list selected", () => {
    expect(labelFor(held, held.commitId)).toBe("HEAD@{3}");
  });

  it("never lends the name to another commit, or to none", () => {
    expect(labelFor(held, "b".repeat(40))).toBeUndefined();
    expect(labelFor(held, null)).toBeUndefined();
    expect(labelFor(held, undefined)).toBeUndefined();
    expect(labelFor(null, held.commitId)).toBeUndefined();
    expect(labelFor({ commitId: "", label: "HEAD@{0}" }, "")).toBeUndefined();
  });
});
