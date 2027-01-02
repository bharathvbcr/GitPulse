// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  describeSparseCheckout,
  normalizeSparsePath,
  parseSparseCheckoutStatus,
  parseSparsePathInput,
  sparseDisableConsequence,
  sparseSwitchToConeConsequence,
  validateSparsePath,
} from "./sparseCheckout";

describe("parseSparseCheckoutStatus", () => {
  it("parses valid cone-mode status and sorts/deduplicates paths", () => {
    expect(
      parseSparseCheckoutStatus({
        enabled: true,
        cone_mode: true,
        paths: ["services/api", "apps/web", "services/api", "  "],
      }),
    ).toEqual({
      enabled: true,
      cone_mode: true,
      paths: ["apps/web", "services/api"],
    });
  });

  it("defaults safely on malformed payloads", () => {
    expect(parseSparseCheckoutStatus(null)).toEqual({
      enabled: false,
      cone_mode: false,
      paths: [],
    });
    expect(parseSparseCheckoutStatus({ enabled: "yes", cone_mode: 1, paths: [42] })).toEqual({
      enabled: false,
      cone_mode: false,
      paths: [],
    });
  });
});

describe("validateSparsePath and normalizeSparsePath", () => {
  it("accepts repository-relative directory paths and normalizes slashes", () => {
    expect(validateSparsePath("packages/core")).toBeNull();
    expect(validateSparsePath("packages\\core\\")).toBeNull();
    expect(normalizeSparsePath("  packages\\core///  ")).toBe("packages/core");
  });

  it("rejects empty, absolute, drive-letter, traversal, dot, NUL, and flag paths", () => {
    expect(validateSparsePath("")).not.toBeNull();
    expect(validateSparsePath("   ")).not.toBeNull();
    expect(validateSparsePath("/etc/passwd")).not.toBeNull();
    expect(validateSparsePath("C:/work/app")).not.toBeNull();
    expect(validateSparsePath("../outside")).not.toBeNull();
    expect(validateSparsePath("apps/../secret")).not.toBeNull();
    expect(validateSparsePath("./apps")).not.toBeNull();
    expect(validateSparsePath("-rf")).not.toBeNull();
    expect(validateSparsePath("--cone")).not.toBeNull();
    expect(validateSparsePath("apps/\0bad")).not.toBeNull();
  });
});

describe("parseSparsePathInput", () => {
  it("splits comma and newline lists, normalizes, and deduplicates", () => {
    expect(parseSparsePathInput("apps/web, packages/ui\napps/web/")).toEqual({
      paths: ["apps/web", "packages/ui"],
      error: null,
    });
  });

  it("returns an error when input is empty or contains an invalid path", () => {
    expect(parseSparsePathInput("   ").error).not.toBeNull();
    expect(parseSparsePathInput("apps/web, ../bad").error).not.toBeNull();
  });
});

describe("describeSparseCheckout and consequences", () => {
  it("describes full checkout, root-only cone, populated cone, and non-cone patterns", () => {
    expect(describeSparseCheckout({ enabled: false, cone_mode: false, paths: [] })).toBe(
      "Full checkout",
    );
    expect(describeSparseCheckout({ enabled: true, cone_mode: true, paths: [] })).toBe(
      "Cone mode · root files only",
    );
    expect(describeSparseCheckout({ enabled: true, cone_mode: true, paths: ["apps/web"] })).toBe(
      "Cone mode · 1 directory",
    );
    expect(
      describeSparseCheckout({ enabled: true, cone_mode: true, paths: ["apps/web", "packages/ui"] }),
    ).toBe("Cone mode · 2 directories");
    expect(
      describeSparseCheckout({ enabled: true, cone_mode: false, paths: ["/*.md", "src/**"] }),
    ).toBe("Custom patterns · 2 rules (read-only)");
  });

  it("explains consequences for disabling sparse checkout and switching from non-cone mode", () => {
    const disableMsg = sparseDisableConsequence({
      enabled: true,
      cone_mode: true,
      paths: ["apps/web"],
    });
    expect(disableMsg).toContain("full working tree");

    const switchMsg = sparseSwitchToConeConsequence({
      enabled: true,
      cone_mode: false,
      paths: ["/*.md", "!secret/**"],
    });
    expect(switchMsg).toContain("custom pattern");
    expect(switchMsg).toContain("cone mode");
  });
});
