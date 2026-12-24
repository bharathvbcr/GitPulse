// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { eachKeysAreUnique } from "../ui/eachKeys";
import { findingKey } from "./summary";
import { parseSecretsReport, type SecretFinding } from "./types";

describe("the folders a scan left out", () => {
  const excluded = (paths: unknown) => parseSecretsReport({ ok: true, findings: [], excluded_paths: paths }).excluded_paths;

  it("are named as sent, without what is no path", () => {
    expect(excluded(["vendor", "", 7, null, "third_party/lib"])).toEqual(["vendor", "third_party/lib"]);
    expect(excluded("vendor")).toEqual([]);
  });

  it("cannot fill the page: long names are cut and the list is capped", () => {
    expect(excluded(["x".repeat(10_000)])[0]).toHaveLength(4_096);
    expect(excluded(Array.from({ length: 1_000 }, (_, index) => `d${index}`))).toHaveLength(256);
  });
});

describe("findingKey", () => {
  const finding: SecretFinding = {
    rule_id: "aws",
    rule_name: "AWS key",
    path: "src/a.ts",
    line: 3,
    confidence: "high",
    location: "tracked",
    secret_group: 1,
  };

  it("tells apart findings that differ in any part a row is about", () => {
    const rows = [
      finding,
      { ...finding, rule_id: "generic" },
      { ...finding, path: "src/b.ts" },
      { ...finding, line: 4 },
      { ...finding, line: null },
      { ...finding, location: "ignored" as const },
      { ...finding, secret_group: 2 },
    ];
    expect(eachKeysAreUnique(rows, findingKey)).toBe(true);
  });

  it("keeps a row's key when the next scan only words it differently", () => {
    expect(findingKey({ ...finding, rule_name: "Amazon key", confidence: "low" })).toBe(findingKey(finding));
  });
});
