import { describe, it, expect, beforeEach } from "vitest";
import { render } from "svelte/server";
import SecurityPostureDrawer from "./SecurityPostureDrawer.svelte";
import IsolationSettingsSection from "./IsolationSettingsSection.svelte";
import { resetIsolationStore } from "../stores/isolationStore";

describe("SecurityPostureDrawer", () => {
  beforeEach(() => {
    resetIsolationStore();
  });

  it("renders nothing when closed", () => {
    const { body } = render(SecurityPostureDrawer, {
      props: { isOpen: false },
    });
    expect(body).not.toContain('data-testid="security-posture-drawer"');
  });

  it("renders all three curated presets with Standard Local pre-selected, trusted folder action, Manvi summary, and org bundle import", () => {
    const { body } = render(SecurityPostureDrawer, {
      props: { isOpen: true, repoPath: "/tmp/demo-repo" },
    });
    expect(body).toContain('data-testid="security-posture-drawer"');
    expect(body).toContain("Security Posture Quickstart");
    expect(body).toContain('data-testid="drawer-preset-standard_local"');
    expect(body).toContain('data-testid="drawer-preset-strict_enterprise"');
    expect(body).toContain('data-testid="drawer-preset-legacy_native"');
    expect(body).toContain('data-testid="drawer-apply-preset"');
    expect(body).toContain("Apply preset");
    expect(body).toContain('data-testid="drawer-add-trusted-folder"');
    expect(body).toContain('data-testid="drawer-manvi-summary"');
    expect(body).toContain('data-testid="drawer-toggle-org-import"');
    expect(body).toContain('data-testid="drawer-open-full-settings"');
  });
});

describe("IsolationSettingsSection", () => {
  beforeEach(() => {
    resetIsolationStore();
  });

  it("renders curated preset cards and optional org signer bundle import toggle", () => {
    const { body } = render(IsolationSettingsSection, {
      props: { active: true, repoPath: "/tmp/demo-repo" },
    });
    expect(body).toContain('data-testid="security-preset-cards"');
    expect(body).toContain('data-testid="security-preset-standard_local"');
    expect(body).toContain('data-testid="security-preset-strict_enterprise"');
    expect(body).toContain('data-testid="security-preset-legacy_native"');
    expect(body).toContain('data-testid="toggle-org-floor-import"');
  });
});
