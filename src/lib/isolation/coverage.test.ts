import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { isBypassProhibitedByPosture, isolationSurfaceCoverage, isSshBlockedByFloor } from "./coverage";
import type { EnterprisePostureFloor } from "./types";

function floor(min_posture: EnterprisePostureFloor["min_posture"]): EnterprisePostureFloor {
  return {
    min_posture,
    mandatory_deny_read: [],
    allowed_domains_cap: [],
    allow_break_glass_devcontainer: false,
  };
}

describe("isolationSurfaceCoverage", () => {
  it("reports native posture accurately across terminals, local Mavi, and remote SSH", () => {
    const rows = isolationSurfaceCoverage("native", "none");
    expect(rows.map((r) => r.id)).toEqual(["terminals", "mavi_local", "remote_ssh"]);
    expect(rows.find((r) => r.id === "terminals")?.status).toBe("Native");
    expect(rows.find((r) => r.id === "terminals")?.tone).toBe("advisory");
    expect(rows.find((r) => r.id === "mavi_local")?.status).toBe("Native");
    expect(rows.find((r) => r.id === "mavi_local")?.tone).toBe("advisory");
    expect(rows.find((r) => r.id === "remote_ssh")?.status).toBe("Fail-closed gate relay");
    expect(rows.find((r) => r.id === "remote_ssh")?.tone).toBe("enforced");
  });

  it("reports contained posture as enforced on terminals and local Mavi", () => {
    const rows = isolationSurfaceCoverage("contained", "enterprise_enforced");
    expect(rows.find((r) => r.id === "terminals")?.status).toBe("Contained");
    expect(rows.find((r) => r.id === "terminals")?.tone).toBe("enforced");
    expect(rows.find((r) => r.id === "terminals")?.detail).toContain("Enterprise floor active");
    expect(rows.find((r) => r.id === "mavi_local")?.status).toBe("Contained");
    expect(rows.find((r) => r.id === "mavi_local")?.tone).toBe("enforced");
    expect(rows.find((r) => r.id === "mavi_local")?.detail).toContain("Bypass disabled");
    expect(rows.find((r) => r.id === "remote_ssh")?.tone).toBe("enforced");
  });

  it("reports container posture as enforced on terminals and fail-closed on local Mavi", () => {
    const rows = isolationSurfaceCoverage("container", "local_advisory");
    expect(rows.find((r) => r.id === "terminals")?.status).toBe("Containerized");
    expect(rows.find((r) => r.id === "terminals")?.tone).toBe("enforced");
    expect(rows.find((r) => r.id === "terminals")?.detail).toContain("Local advisory floor active");
    expect(rows.find((r) => r.id === "mavi_local")?.status).toBe("Blocked (fail-closed)");
    expect(rows.find((r) => r.id === "mavi_local")?.tone).toBe("blocked");
  });
});

describe("remote SSH under an enterprise floor", () => {
  it("blocks SSH only under a verified non-Native floor", () => {
    expect(isSshBlockedByFloor(null)).toBe(false);
    expect(isSshBlockedByFloor(undefined)).toBe(false);
    expect(isSshBlockedByFloor(floor("native"))).toBe(false);
    expect(isSshBlockedByFloor(floor("contained"))).toBe(true);
    expect(isSshBlockedByFloor(floor("container"))).toBe(true);
  });

  it("reports remote SSH as blocked in the coverage rows under a non-Native floor", () => {
    const rows = isolationSurfaceCoverage("contained", "enterprise_enforced", floor("contained"));
    const ssh = rows.find((r) => r.id === "remote_ssh");
    expect(ssh?.status).toBe("Blocked (fail-closed)");
    expect(ssh?.tone).toBe("blocked");
    expect(ssh?.detail).toContain("contained");
    const nativeFloor = isolationSurfaceCoverage("native", "enterprise_enforced", floor("native"));
    expect(nativeFloor.find((r) => r.id === "remote_ssh")?.tone).toBe("enforced");
  });
});

describe("isBypassProhibitedByPosture", () => {
  it("allows bypass only under native posture", () => {
    expect(isBypassProhibitedByPosture("native")).toBe(false);
    expect(isBypassProhibitedByPosture("contained")).toBe(true);
    expect(isBypassProhibitedByPosture("container")).toBe(true);
  });
});

describe("isolation UI wiring contracts", () => {
  it("IsolationSettingsSection renders per-surface enforcement coverage", () => {
    const src = readFileSync(
      resolve(__dirname, "../components/IsolationSettingsSection.svelte"),
      "utf8",
    );
    expect(src).toContain("isolationSurfaceCoverage");
    expect(src).toContain('data-testid="isolation-surface-coverage"');
    expect(src).toContain("Enforcement coverage");
  });

  it("MaviModePicker disables bypass under non-native isolation posture", () => {
    const src = readFileSync(
      resolve(__dirname, "../components/mavi/MaviModePicker.svelte"),
      "utf8",
    );
    expect(src).toContain("isBypassProhibitedByPosture");
    expect(src).toContain("MAVI_ISOLATION_BYPASS_NOTE");
    expect(src).toContain("isBypassBlocked");
  });

  it("MaviNewThread clamps bypass and surfaces the Container posture notice", () => {
    const src = readFileSync(
      resolve(__dirname, "../components/mavi/MaviNewThread.svelte"),
      "utf8",
    );
    expect(src).toContain("isBypassProhibitedByPosture");
    expect(src).toContain("localContainerBlocked");
    expect(src).toContain('data-testid="mavi-container-posture-notice"');
    expect(src).toContain("isSshBlockedByFloor");
    expect(src).toContain('data-testid="mavi-ssh-floor-blocked-note"');
  });
});
