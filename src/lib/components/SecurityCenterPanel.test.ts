import { render } from "svelte/server";
import { afterEach, describe, expect, it } from "vitest";
import {
  requestSecurityCenterFocus,
  takeSecurityCenterFocus,
} from "../security/securityCenterFocus";
import { WORKSPACE_PANEL_REGISTRY } from "../views/viewRegistry";
import SecurityCenterPanel from "./SecurityCenterPanel.svelte";

afterEach(() => {
  takeSecurityCenterFocus();
});

describe("SecurityCenterPanel (Primary GitPulse local mode)", () => {
  it("registers security_center in WORKSPACE_PANEL_REGISTRY under agents", () => {
    expect(WORKSPACE_PANEL_REGISTRY.security_center).toMatchObject({
      id: "security_center",
      surface: "agents",
      mode: "security_center",
      label: "Security Center",
    });
  });

  it("renders local trust, per-repo grants, and always_ask overrides without sign-in", () => {
    const { body } = render(SecurityCenterPanel, {
      props: {
        mode: "local",
        initialSection: "local_trust",
        initialInventory: {
          grants: [
            {
              repository: "/code/app/.git",
              approved: "/code/app",
              granted_by: "desktop",
              granted_at: 1_700_000_000,
              live: true,
            },
          ],
          folders: [],
          always_ask: [
            {
              repository: "/code/untrusted/.git",
              granted_at: 1_700_000_100,
              live: true,
            },
          ],
          truncated: false,
          unreadable: 0,
          from_legacy_store: false,
        },
      },
    });

    expect(body).toContain('data-testid="security-center-workspace"');
    expect(body).toContain('data-mode="local"');
    expect(body).toContain('data-testid="security-center-nav-local_trust"');
    expect(body).toContain('data-testid="security-center-nav-clone_policy"');
    expect(body).not.toContain('data-testid="security-center-nav-killswitch"');
    expect(body).toContain("No sign-in required.");
    expect(body).toContain("/code/app");
    expect(body).toContain("/code/untrusted/.git");
    expect(body).toContain('data-testid="security-center-revoke-grant"');
    expect(body).toContain('data-testid="security-center-approve-always-ask"');
  });

  it("renders clone policy section with staging gate always enforced", () => {
    const { body } = render(SecurityCenterPanel, {
      props: {
        mode: "local",
        initialSection: "clone_policy",
        initialInventory: {
          grants: [],
          folders: [],
          always_ask: [],
          truncated: false,
          unreadable: 0,
          from_legacy_store: false,
        },
      },
    });

    expect(body).toContain('data-testid="security-center-section-clone_policy"');
    expect(body).toContain('data-testid="clone-gate-enforced-badge"');
    expect(body).toContain("--no-checkout");
    expect(body).toContain("GIT_LFS_SKIP_SMUDGE=1");
    expect(body).toContain("inert repository inspection");
  });

  it("consumes deep-link focus requests once", () => {
    requestSecurityCenterFocus({ section: "clone_policy", openSurface: false });
    expect(takeSecurityCenterFocus()).toMatchObject({ section: "clone_policy" });
    expect(takeSecurityCenterFocus()).toBeNull();
  });
});
