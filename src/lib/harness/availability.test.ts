import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import type { HarnessStatus } from "../stores/harnessStore";
import {
  harnessPermissionMode,
  harnessPermissionSummary,
  harnessPostureLabel,
  harnessPosturePresentation,
} from "./availability";

function status(
  overrides: Partial<HarnessStatus>,
): HarnessStatus {
  return {
    available: false,
    binary: "",
    protocol: 0,
    posture: "",
    ops: [],
    error: "",
    error_code: "",
    ...overrides,
  };
}

describe("harness permission availability", () => {
  it("permits unchecked mutations only when MANVI is not installed", () => {
    expect(
      harnessPermissionMode(status({ error_code: "not_installed" })),
    ).toBe("unguarded");

    for (const error_code of [
      "unavailable",
      "timeout",
      "protocol",
      "busy",
      "refused",
    ]) {
      expect(harnessPermissionMode(status({ error_code }))).toBe("blocked");
    }
  });

  it("keeps connected and not-yet-probed states distinct", () => {
    expect(harnessPermissionMode(null)).toBe("not-probed");
    expect(harnessPermissionMode(status({ available: true }))).toBe("connected");
  });

  it("never tells users a failing policy gate is unchecked mode", () => {
    const summary = harnessPermissionSummary(
      status({ error_code: "timeout", error: "handshake timed out" }),
    );
    expect(summary).toContain("blocked");
    expect(summary).not.toContain("still work");
    expect(summary).not.toContain("unchecked mode");
  });

  it("shows Manvi's posture as words, never the raw value, and nothing when there is none", () => {
    expect(harnessPostureLabel("host")).toBe("No task required (hard rules still apply)");
    expect(harnessPostureLabel("Host ")).toBe("No task required (hard rules still apply)");
    expect(harnessPostureLabel("devcouncil")).toBe("Task required");
    expect(harnessPostureLabel("strict_write")).toBe("strict write");
    expect(harnessPostureLabel("")).toBeNull();
    expect(harnessPostureLabel("   ")).toBeNull();
    expect(harnessPostureLabel(undefined)).toBeNull();
    expect(readFileSync(new URL("../components/ManviConnection.svelte", import.meta.url), "utf8")).not.toContain("harness.posture}");
  });

  it("routes every MANVI status surface through the same permission truth", () => {
    const components = [
      "../components/HarnessBadge.svelte",
      "../components/ManviConnection.svelte",
      // Whether Overview offers Policy activity is decided here, for WorkView and the
      // palette (its own module, so neither pulls policyPresentation into the entry chunk).
      "./policyActivityVisible.ts",
    ].map((path) => readFileSync(new URL(path, import.meta.url), "utf8"));

    for (const source of components) {
      expect(source).toContain("harnessPermissionMode");
    }
    expect(components.join("\n")).not.toContain("GitPulse still works");
    expect(components.join("\n")).not.toContain("unchecked mode");
  });

  it("maps devcouncil, host, strict, dev, and yolo to consistent posture presentations across all surfaces", () => {
    expect(harnessPosturePresentation("strict")).toMatchObject({
      badge: "Strict",
      tone: "ok",
      relaxed: false,
      description: "All rules enforced",
      nonStrictReason: "",
    });
    expect(harnessPosturePresentation("devcouncil")).toMatchObject({
      badge: "Strict",
      tone: "ok",
      relaxed: false,
      description: "Task required",
      nonStrictReason: "",
    });
    expect(harnessPosturePresentation("host")).toMatchObject({
      badge: "Host",
      tone: "warn",
      relaxed: true,
      description: "No task required (hard rules still apply)",
    });
    expect(harnessPosturePresentation("dev")).toMatchObject({
      badge: "Dev",
      tone: "warn",
      relaxed: true,
      description: "Soft rules advisory (hard rules still apply)",
    });
    expect(harnessPosturePresentation("YOLO")).toMatchObject({
      badge: "YOLO",
      tone: "danger",
      relaxed: true,
      description: "Policy gates disabled",
    });
    expect(harnessPosturePresentation("custom_mode")).toMatchObject({
      badge: "custom mode",
      tone: "unknown",
      relaxed: false,
      description: "custom mode",
    });
    expect(harnessPosturePresentation("")).toBeNull();
    expect(harnessPosturePresentation(null)).toBeNull();

    for (const path of [
      "../components/HarnessBadge.svelte",
      "../components/ManviConnection.svelte",
      "../components/PolicyActivity.svelte",
      "../components/mavi/MaviModePicker.svelte",
    ]) {
      const src = readFileSync(new URL(path, import.meta.url), "utf8");
      expect(src, path).toContain("harnessPosturePresentation");
    }
  });
});
