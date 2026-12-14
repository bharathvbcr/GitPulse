/**
 * Unified role-gated policy engine for the shared Security Center workspace.
 *
 * Primary GitPulse operates in `mode: "local"` with zero sign-in or network
 * requirements. GitPulse Labs operates in `mode: "enterprise"`, unlocking
 * role-gated Team Spaces, Governance, Kill Switch, Org Policies, SSO/SCIM,
 * and Audit Log sections alongside the always-available local trust sections.
 */

export type SecurityCenterMode = "local" | "enterprise";

export type SecurityRole =
  | "local"
  | "owner"
  | "admin"
  | "approver"
  | "developer"
  | "auditor";

export type LocalSecuritySectionId = "local_trust" | "clone_policy";

export type EnterpriseSecuritySectionId =
  | "spaces"
  | "members"
  | "grants"
  | "governance"
  | "killswitch"
  | "policies"
  | "identity"
  | "audit";

export type SecuritySectionId = LocalSecuritySectionId | EnterpriseSecuritySectionId;

export interface SecuritySectionSpec {
  id: SecuritySectionId;
  group: "local" | "enterprise";
  label: string;
  summary: string;
  /** Roles allowed to mutate settings in this section (enterprise mode). */
  writeRoles: readonly SecurityRole[];
}

export const SECURITY_SECTIONS: readonly SecuritySectionSpec[] = [
  {
    id: "local_trust",
    group: "local",
    label: "Local Trust",
    summary: "Trusted Folders, per-repository grants & always-ask overrides",
    writeRoles: ["local", "owner", "admin", "approver", "developer", "auditor"],
  },
  {
    id: "clone_policy",
    group: "local",
    label: "Clone Policy",
    summary: "Two-phase staging gate, LFS smudge & submodule defaults",
    writeRoles: ["local", "owner", "admin", "approver", "developer", "auditor"],
  },
  {
    id: "spaces",
    group: "enterprise",
    label: "Spaces",
    summary: "Create spaces, attach repositories, presence keys",
    writeRoles: ["owner", "admin"],
  },
  {
    id: "members",
    group: "enterprise",
    label: "Members",
    summary: "Roster, invites, roles & verified devices",
    writeRoles: ["owner", "admin"],
  },
  {
    id: "grants",
    group: "enterprise",
    label: "Capability Grants",
    summary: "Scoped device grants from Space roster",
    writeRoles: ["owner", "admin"],
  },
  {
    id: "governance",
    group: "enterprise",
    label: "Governance & Quorum",
    summary: "Pause-lock, M-of-N peer quorum & multi-agent approvals",
    writeRoles: ["owner", "admin", "approver"],
  },
  {
    id: "killswitch",
    group: "enterprise",
    label: "Kill Switch",
    summary: "Signed emergency halt & local enforcement",
    writeRoles: ["owner", "admin"],
  },
  {
    id: "policies",
    group: "enterprise",
    label: "Org Policies",
    summary: "Signed policy bundles & key pinning",
    writeRoles: ["owner", "admin"],
  },
  {
    id: "identity",
    group: "enterprise",
    label: "SSO, Relay & SCIM",
    summary: "Enterprise OIDC SSO, relay discovery & SCIM 2.0 provisioning",
    writeRoles: ["owner", "admin"],
  },
  {
    id: "audit",
    group: "enterprise",
    label: "Audit Logs",
    summary: "Local JSON export & Enterprise batch upload",
    writeRoles: ["owner", "admin", "auditor"],
  },
];

export interface PolicyEvaluationContext {
  mode: SecurityCenterMode;
  signedIn: boolean;
  role: SecurityRole;
  tierId?: string | null;
}

export interface SectionAccessDecision {
  visible: boolean;
  editable: boolean;
  requiresSignIn: boolean;
  reason: string | null;
}

export function normalizeSecurityRole(role: string | null | undefined): SecurityRole {
  const lower = (role ?? "").trim().toLowerCase();
  if (
    lower === "owner" ||
    lower === "admin" ||
    lower === "approver" ||
    lower === "developer" ||
    lower === "auditor"
  ) {
    return lower;
  }
  return "developer";
}

export function visibleSectionsForMode(mode: SecurityCenterMode): SecuritySectionSpec[] {
  if (mode === "local") {
    return SECURITY_SECTIONS.filter((s) => s.group === "local");
  }
  return [...SECURITY_SECTIONS];
}

export function evaluateSectionAccess(
  sectionId: SecuritySectionId,
  ctx: PolicyEvaluationContext,
): SectionAccessDecision {
  const spec = SECURITY_SECTIONS.find((s) => s.id === sectionId);
  if (!spec) {
    return {
      visible: false,
      editable: false,
      requiresSignIn: false,
      reason: "Unknown security section",
    };
  }

  // Local sections are always visible and editable without sign-in or network access.
  if (spec.group === "local") {
    return {
      visible: true,
      editable: true,
      requiresSignIn: false,
      reason: null,
    };
  }

  // Enterprise sections are hidden in Primary GitPulse local mode.
  if (ctx.mode === "local") {
    return {
      visible: false,
      editable: false,
      requiresSignIn: false,
      reason: "Enterprise controls require GitPulse Labs.",
    };
  }

  if (!ctx.signedIn) {
    return {
      visible: true,
      editable: false,
      requiresSignIn: true,
      reason: "Sign in to your GitPulse Labs account to manage enterprise security controls.",
    };
  }

  const canWrite = spec.writeRoles.includes(ctx.role);
  if (!canWrite) {
    return {
      visible: true,
      editable: false,
      requiresSignIn: false,
      reason: `Read-only for role "${ctx.role}". Required role: ${spec.writeRoles.join(", ")}.`,
    };
  }

  return {
    visible: true,
    editable: true,
    requiresSignIn: false,
    reason: null,
  };
}
