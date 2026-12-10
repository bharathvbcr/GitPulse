import type { EnterprisePostureFloor, IsolationPolicy, IsolationPosture } from "./types";

export type SurfaceEnforcementStatus = "sandboxed" | "blocked" | "native" | "limited";

export interface SurfaceEnforcementRow {
  id: "terminals" | "mavi_claude" | "mavi_codex" | "mavi_acp" | "mavi_ssh";
  surface: string;
  status: SurfaceEnforcementStatus;
  badge: string;
  detail: string;
}

/**
 * True when a verified non-Native enterprise posture floor is active.
 * Remote SSH Mavi threads are refused fail-closed under any active non-Native floor.
 */
export function isSshBlockedByFloor(floor: EnterprisePostureFloor | null): boolean {
  return Boolean(floor && floor.min_posture !== "native");
}

/**
 * True when local Mavi threads (Claude/Codex/ACP) are blocked fail-closed by posture.
 * Containerized Mavi is unsupported, so Container posture blocks all local Mavi starts.
 */
export function isLocalMaviBlockedByPosture(posture: IsolationPosture): boolean {
  return posture === "container";
}

/**
 * True when `bypass` permission mode is blocked by the effective isolation posture.
 */
export function isBypassBlockedByPosture(posture: IsolationPosture): boolean {
  return posture !== "native";
}

/**
 * Computes the honest per-surface enforcement matrix for the Runtime Isolation panel.
 */
export function getSurfaceEnforcementRows(
  policy: IsolationPolicy,
  floor: EnterprisePostureFloor | null,
): SurfaceEnforcementRow[] {
  const posture = policy.posture;
  const sshBlocked = isSshBlockedByFloor(floor);

  const terminals: SurfaceEnforcementRow =
    posture === "container"
      ? {
          id: "terminals",
          surface: "Terminals",
          status: "sandboxed",
          badge: "Sandboxed",
          detail: "OCI container / microVM with egress proxy",
        }
      : posture === "contained"
        ? {
            id: "terminals",
            surface: "Terminals",
            status: "sandboxed",
            badge: "Sandboxed",
            detail: "Provider sandbox or Waylode OS sandbox",
          }
        : {
            id: "terminals",
            surface: "Terminals",
            status: "native",
            badge: "Native",
            detail: "Host execution with trust, command, and hook gates",
          };

  const maviClaude: SurfaceEnforcementRow =
    posture === "container"
      ? {
          id: "mavi_claude",
          surface: "Mavi Claude (local)",
          status: "blocked",
          badge: "Blocked",
          detail: "Blocked fail-closed under Container isolation (use containerized terminal)",
        }
      : posture === "contained"
        ? {
            id: "mavi_claude",
            surface: "Mavi Claude (local)",
            status: "sandboxed",
            badge: "Sandboxed",
            detail: "Claude --settings sandbox enforced; bypass mode blocked",
          }
        : {
            id: "mavi_claude",
            surface: "Mavi Claude (local)",
            status: "native",
            badge: "Native",
            detail: "Host execution; all permission modes available",
          };

  const maviCodex: SurfaceEnforcementRow =
    posture === "container"
      ? {
          id: "mavi_codex",
          surface: "Mavi Codex (local)",
          status: "blocked",
          badge: "Blocked",
          detail: "Blocked fail-closed under Container isolation (use containerized terminal)",
        }
      : posture === "contained"
        ? {
            id: "mavi_codex",
            surface: "Mavi Codex (local)",
            status: "sandboxed",
            badge: "Sandboxed",
            detail: "Codex workspace-write / read-only sandbox; bypass mode blocked",
          }
        : {
            id: "mavi_codex",
            surface: "Mavi Codex (local)",
            status: "native",
            badge: "Native",
            detail: "Host execution; all permission modes available",
          };

  const maviAcp: SurfaceEnforcementRow =
    posture === "native"
      ? {
          id: "mavi_acp",
          surface: "Mavi ACP (local)",
          status: "native",
          badge: "Native",
          detail: "Host execution for custom ACP launcher binaries",
        }
      : {
          id: "mavi_acp",
          surface: "Mavi ACP (local)",
          status: "blocked",
          badge: "Blocked",
          detail: `Blocked fail-closed under ${posture} isolation (requires Native isolation)`,
        };

  const maviSsh: SurfaceEnforcementRow = sshBlocked
    ? {
        id: "mavi_ssh",
        surface: "Remote SSH Mavi",
        status: "blocked",
        badge: "Blocked",
        detail: `Blocked fail-closed by ${floor?.min_posture} floor (requires Native isolation or supervised backend)`,
      }
    : {
        id: "mavi_ssh",
        surface: "Remote SSH Mavi",
        status: "limited",
        badge: "Limited",
        detail: "Runs on remote host (Plan only, Ask first, Edit files; no local sandbox)",
      };

  return [terminals, maviClaude, maviCodex, maviAcp, maviSsh];
}
