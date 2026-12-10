/**
 * Per-surface isolation coverage descriptions and bypass-floor helpers shared
 * by Settings (`IsolationSettingsSection.svelte`) and Mavi mode pickers.
 */
import type { EnterprisePostureFloor, FloorTrustLevel, IsolationPosture } from "./types";

export interface SurfaceCoverage {
  id: "terminals" | "mavi_local" | "remote_ssh";
  label: string;
  status: string;
  detail: string;
  tone: "enforced" | "blocked" | "advisory";
}

/**
 * Returns true when the effective isolation posture prohibits `bypass` mode
 * on local Mavi and terminal launches (`contained` or `container`).
 */
export function isBypassProhibitedByPosture(posture: IsolationPosture): boolean {
  return posture !== "native";
}

/**
 * True when a verified non-Native enterprise posture floor is active. Remote
 * SSH Mavi threads cannot enforce an isolated posture on the remote host, so
 * the host refuses them fail-closed at start, mode switch and reconnect.
 */
export function isSshBlockedByFloor(floor: EnterprisePostureFloor | null | undefined): boolean {
  return Boolean(floor && floor.min_posture !== "native");
}

/**
 * Computes accurate per-surface enforcement status for the active isolation
 * posture and floor trust level. `floor` is the verified enterprise floor, if
 * any; a non-Native floor blocks remote SSH Mavi threads.
 */
export function isolationSurfaceCoverage(
  posture: IsolationPosture,
  trustLevel: FloorTrustLevel,
  floor: EnterprisePostureFloor | null = null,
): readonly SurfaceCoverage[] {
  const floorLabel =
    trustLevel === "enterprise_enforced"
      ? "Enterprise floor active"
      : trustLevel === "local_advisory"
        ? "Local advisory floor active"
        : "User policy";

  const terminals: SurfaceCoverage =
    posture === "container"
      ? {
          id: "terminals",
          label: "Terminals",
          status: "Containerized",
          detail: `Ephemeral OCI container / microVM with Option A git boundary and egress proxy (${floorLabel}).`,
          tone: "enforced",
        }
      : posture === "contained"
        ? {
            id: "terminals",
            label: "Terminals",
            status: "Contained",
            detail: `Provider-native sandboxing (Claude/Codex/Agy) or Seatbelt/bwrap for shells; Bypass disabled (${floorLabel}).`,
            tone: "enforced",
          }
        : {
            id: "terminals",
            label: "Terminals",
            status: "Native",
            detail: "Host execution with repository trust and Waylode PreToolUse command gates.",
            tone: "advisory",
          };

  const maviLocal: SurfaceCoverage =
    posture === "container"
      ? {
          id: "mavi_local",
          label: "Local Mavi (Claude / Codex / ACP)",
          status: "Blocked (fail-closed)",
          detail:
            "Host-native Mavi threads are refused at the Container isolation level; start a containerized terminal instead.",
          tone: "blocked",
        }
      : posture === "contained"
        ? {
            id: "mavi_local",
            label: "Local Mavi (Claude / Codex / ACP)",
            status: "Contained",
            detail:
              "Claude --settings sandbox & deny rules, Codex ReadOnly/WorkspaceWrite only, ACP wrapped in Seatbelt/bwrap with credential sockets stripped; Bypass disabled.",
            tone: "enforced",
          }
        : {
            id: "mavi_local",
            label: "Local Mavi (Claude / Codex / ACP)",
            status: "Native",
            detail: "Host execution with repository trust and explicit Bypass acknowledgement.",
            tone: "advisory",
          };

  const remoteSsh: SurfaceCoverage = isSshBlockedByFloor(floor)
    ? {
        id: "remote_ssh",
        label: "Remote SSH sessions",
        status: "Blocked (fail-closed)",
        detail: `Remote SSH Mavi threads are refused by the active ${floor?.min_posture} enterprise floor (requires Native isolation or a future supervised backend).`,
        tone: "blocked",
      }
    : {
        id: "remote_ssh",
        label: "Remote SSH sessions",
        status: "Fail-closed gate relay",
        detail:
          "Unattended modes refused; Mac-signed Ed25519 verdicts via waylode-gate-proxy fail closed before the PreToolUse hook timeout on disconnect or replay.",
        tone: "enforced",
      };

  return [terminals, maviLocal, remoteSsh];
}
