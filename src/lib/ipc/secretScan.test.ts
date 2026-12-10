import { describe, expect, it } from "vitest";
import { IpcError } from "./invoke";
import { readSecretScanRefusal } from "./secretScan";

describe("readSecretScanRefusal", () => {
  it("extracts finding-bound approval and policy flags from secret_scan_blocked detail", () => {
    const err = new IpcError("secret_scan_blocked", "Commit blocked", {
      gate: "commit",
      override_allowed: true,
      override_requires_reason: true,
      override_approval: {
        gate: "commit",
        object_digest: "abc123",
        finding_fingerprints: ["hit:111"],
        skip_fingerprints: [],
      },
    });
    expect(readSecretScanRefusal(err)).toEqual({
      gate: "commit",
      overrideAllowed: true,
      overrideRequiresReason: true,
      approval: {
        gate: "commit",
        object_digest: "abc123",
        finding_fingerprints: ["hit:111"],
        skip_fingerprints: [],
      },
    });
  });

  it("disables override when repository policy disallows overrides", () => {
    const err = new IpcError("secret_scan_blocked", "Commit blocked", {
      gate: "commit",
      override_allowed: false,
      override_requires_reason: false,
      override_approval: null,
    });
    expect(readSecretScanRefusal(err)).toEqual({
      gate: "commit",
      overrideAllowed: false,
      overrideRequiresReason: false,
      approval: null,
    });
  });

  it("returns null for non-secret-scan errors", () => {
    expect(readSecretScanRefusal(new IpcError("unclassified", "boom"))).toBeNull();
    expect(readSecretScanRefusal(new Error("boom"))).toBeNull();
  });
});
