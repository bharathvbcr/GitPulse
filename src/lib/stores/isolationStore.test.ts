import { describe, it, expect, beforeEach } from "vitest";
import { get } from "svelte/store";
import {
  DEFAULT_AGENT_ALLOWED_DOMAINS,
  DEFAULT_ISOLATION_POLICY,
  LEGACY_NATIVE_POLICY,
  SECURITY_PRESETS,
  STANDARD_LOCAL_POLICY,
  STRICT_ENTERPRISE_POLICY,
  applySecurityPreset,
  detectSecurityPreset,
  isolationStore,
  resetIsolationStore,
} from "./isolationStore";

describe("isolationStore security presets", () => {
  beforeEach(() => {
    resetIsolationStore();
  });

  it("defaults new workspaces to Standard Local (contained + default agent allowlist)", () => {
    expect(DEFAULT_ISOLATION_POLICY.posture).toBe("contained");
    expect(DEFAULT_ISOLATION_POLICY.egress.mode).toBe("allowlist");
    expect(DEFAULT_ISOLATION_POLICY.egress.allowed_domains).toEqual(
      DEFAULT_AGENT_ALLOWED_DOMAINS,
    );
    expect(detectSecurityPreset(DEFAULT_ISOLATION_POLICY)).toBe("standard_local");
  });

  it("exposes three offline-capable curated security presets", () => {
    const ids = SECURITY_PRESETS.map((p) => p.id);
    expect(ids).toEqual(["standard_local", "strict_enterprise", "legacy_native"]);
    for (const preset of SECURITY_PRESETS) {
      expect(preset.offline_capable).toBe(true);
      expect(preset.name.length).toBeGreaterThan(0);
      expect(preset.tagline.length).toBeGreaterThan(0);
    }
  });

  it("detects each curated preset and returns null for custom combinations", () => {
    expect(detectSecurityPreset(STANDARD_LOCAL_POLICY)).toBe("standard_local");
    expect(detectSecurityPreset(STRICT_ENTERPRISE_POLICY)).toBe("strict_enterprise");
    expect(detectSecurityPreset(LEGACY_NATIVE_POLICY)).toBe("legacy_native");

    const custom = {
      ...STANDARD_LOCAL_POLICY,
      egress: { ...STANDARD_LOCAL_POLICY.egress, mode: "open" as const },
    };
    expect(detectSecurityPreset(custom)).toBeNull();
  });

  it("applies presets locally when outside Tauri runtime", async () => {
    await applySecurityPreset("strict_enterprise");
    let state = get(isolationStore);
    expect(state.policy.posture).toBe("container");
    expect(state.policy.egress.mode).toBe("allowlist");

    await applySecurityPreset("legacy_native");
    state = get(isolationStore);
    expect(state.policy.posture).toBe("native");
    expect(state.policy.egress.mode).toBe("open");

    await applySecurityPreset("standard_local");
    state = get(isolationStore);
    expect(state.policy.posture).toBe("contained");
    expect(state.policy.egress.mode).toBe("allowlist");
  });
});
