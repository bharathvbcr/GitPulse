import { describe, expect, it } from "vitest";
import { parseGhAuthStatus, parseWaylodeDoctorSummary } from "./onboardingPreflight";

describe("onboardingPreflight parsers", () => {
  it("parses valid gh auth status payloads", () => {
    expect(
      parseGhAuthStatus({
        cli_present: true,
        authenticated: true,
        host: "github.com",
        detail: null,
      }),
    ).toEqual({
      cli_present: true,
      authenticated: true,
      host: "github.com",
      detail: null,
    });

    expect(
      parseGhAuthStatus({
        cli_present: false,
        authenticated: false,
        host: "",
        detail: "Install gh",
      }),
    ).toEqual({
      cli_present: false,
      authenticated: false,
      host: "github.com",
      detail: "Install gh",
    });
  });

  it("rejects malformed gh auth status payloads", () => {
    expect(() => parseGhAuthStatus(null)).toThrow();
    expect(() => parseGhAuthStatus({ cli_present: "yes", authenticated: false })).toThrow();
  });

  it("parses healthy and degraded waylode doctor summary payloads", () => {
    const healthy = parseWaylodeDoctorSummary({
      available: true,
      ok: true,
      binaries_installed: 8,
      binaries_total: 8,
      missing_binaries: [],
      stale_process_count: 0,
      mcp_issue_count: 0,
      warnings: [],
      remediation_command: null,
    });
    expect(healthy.ok).toBe(true);
    expect(healthy.remediation_command).toBeNull();

    const degraded = parseWaylodeDoctorSummary({
      available: false,
      ok: false,
      binaries_installed: 0,
      binaries_total: 0,
      missing_binaries: [],
      stale_process_count: 0,
      mcp_issue_count: 0,
      warnings: ["The `waylode` CLI was not found on PATH."],
      remediation_command: "waylode doctor --fix",
    });
    expect(degraded.available).toBe(false);
    expect(degraded.warnings).toHaveLength(1);
    expect(degraded.remediation_command).toBe("waylode doctor --fix");
  });

  it("rejects malformed waylode doctor summaries", () => {
    expect(() => parseWaylodeDoctorSummary(undefined)).toThrow();
    expect(() => parseWaylodeDoctorSummary({ available: "true", ok: true })).toThrow();
  });
});
