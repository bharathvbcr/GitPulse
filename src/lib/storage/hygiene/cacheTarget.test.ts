// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { hygieneTarget } from "./cacheTarget";

describe("the target of a shared-cache entry", () => {
  it("previews a confirm-only entry under the backup target, never as a cache", () => {
    expect(hygieneTarget({ id: "workbench.sqlite.pre-schema-11.bak", confirm_only: true })).toBe("backup:workbench.sqlite.pre-schema-11.bak");
    expect(hygieneTarget({ id: "go", confirm_only: false })).toBe("cache:go");
  });

  it("names an old compiler cache by its folder", () => {
    const id = "old-compiler-cache:/r/.git/gitpulse/build-cache";
    expect(hygieneTarget({ id, confirm_only: true })).toBe(id);
  });
});
