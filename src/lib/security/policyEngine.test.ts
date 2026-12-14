import { describe, expect, it } from "vitest";
import {
  evaluateSectionAccess,
  normalizeSecurityRole,
  visibleSectionsForMode,
} from "./policyEngine";

describe("Security Center unified policy engine", () => {
  it("shows only local sections in local mode and allows editing without sign-in", () => {
    const sections = visibleSectionsForMode("local");
    expect(sections.map((s) => s.id)).toEqual(["local_trust", "clone_policy"]);

    for (const s of sections) {
      expect(
        evaluateSectionAccess(s.id, { mode: "local", signedIn: false, role: "local" }),
      ).toEqual({
        visible: true,
        editable: true,
        requiresSignIn: false,
        reason: null,
      });
    }

    expect(
      evaluateSectionAccess("killswitch", { mode: "local", signedIn: false, role: "local" }),
    ).toMatchObject({ visible: false, editable: false });
  });

  it("shows all local and enterprise sections in enterprise mode", () => {
    const sections = visibleSectionsForMode("enterprise");
    expect(sections.map((s) => s.id)).toEqual([
      "local_trust",
      "clone_policy",
      "spaces",
      "members",
      "grants",
      "governance",
      "killswitch",
      "policies",
      "identity",
      "audit",
    ]);
  });

  it("keeps local sections editable even when signed out in enterprise mode", () => {
    expect(
      evaluateSectionAccess("local_trust", { mode: "enterprise", signedIn: false, role: "developer" }),
    ).toMatchObject({ visible: true, editable: true, requiresSignIn: false });

    expect(
      evaluateSectionAccess("spaces", { mode: "enterprise", signedIn: false, role: "developer" }),
    ).toMatchObject({ visible: true, editable: false, requiresSignIn: true });
  });

  it("enforces role-gated write access across owner, admin, approver, auditor, and developer", () => {
    expect(
      evaluateSectionAccess("governance", { mode: "enterprise", signedIn: true, role: "approver" }),
    ).toMatchObject({ visible: true, editable: true });

    expect(
      evaluateSectionAccess("killswitch", { mode: "enterprise", signedIn: true, role: "approver" }),
    ).toMatchObject({ visible: true, editable: false });

    expect(
      evaluateSectionAccess("audit", { mode: "enterprise", signedIn: true, role: "auditor" }),
    ).toMatchObject({ visible: true, editable: true });

    expect(
      evaluateSectionAccess("governance", { mode: "enterprise", signedIn: true, role: "auditor" }),
    ).toMatchObject({ visible: true, editable: false });

    expect(
      evaluateSectionAccess("identity", { mode: "enterprise", signedIn: true, role: "admin" }),
    ).toMatchObject({ visible: true, editable: true });

    expect(normalizeSecurityRole("OWNER")).toBe("owner");
    expect(normalizeSecurityRole("unknown")).toBe("developer");
  });
});
