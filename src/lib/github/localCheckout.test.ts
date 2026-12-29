// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { checkoutsByRepository } from "./localCheckout";

describe("checkoutsByRepository", () => {
  const remotes: Record<string, string> = {
    "/code/web": "acme/web",
    "/code/copy": "Acme/Web",
    "/code/other": "other-org/api",
  };
  const read = async (path: string) => {
    const repository = remotes[path];
    if (!repository) throw new Error("no remote");
    return { repository };
  };

  it("goes by the repository a checkout works with, never by its folder name", async () => {
    const found = await checkoutsByRepository(["/code/web", "/code/other"], read);
    expect(found.get("acme/web")).toBe("/code/web");
    expect(found.get("other-org/web")).toBeUndefined();
    expect(found.get("other-org/api")).toBe("/code/other");
  });

  it("keeps the first of two checkouts, and leaves out one whose remote can't be read", async () => {
    const found = await checkoutsByRepository(["/code/none", "/code/copy", "/code/web"], read);
    expect([...found]).toEqual([["acme/web", "/code/copy"]]);
  });
});
