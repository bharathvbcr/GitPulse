import { request } from "./client";

export type UpgradeConsentState = "pending" | "approved" | "declined";

export interface ProfileUpgradeStatus {
  needs_upgrade: boolean;
  current_version: number | null;
  target_version: number;
  consent: UpgradeConsentState;
  profile_path: string;
  backup_path: string | null;
}

export interface ProfileUpgradeConfirmResult {
  upgraded: boolean;
  from: number;
  to: number;
  backup: string | null;
}

export interface ProfileUpgradePrompt {
  title: string;
  message: string;
  confirmLabel?: string;
  cancelLabel?: string;
}

export interface ProfileUpgradeIO {
  status: () => Promise<ProfileUpgradeStatus>;
  confirm: () => Promise<ProfileUpgradeConfirmResult>;
  decline: () => Promise<void>;
}

export type ProfileUpgradeResolution =
  | { allowed: true; upgraded: boolean; backup: string | null; status: ProfileUpgradeStatus }
  | { allowed: false; declined: boolean; message: string; status: ProfileUpgradeStatus };

export async function getProfileUpgradeStatus(): Promise<ProfileUpgradeStatus> {
  const raw = (await request("profile.upgrade.status", {})) as Record<string, unknown>;
  const consent = raw.consent === "approved" || raw.consent === "declined" ? raw.consent : "pending";
  return {
    needs_upgrade: Boolean(raw.needs_upgrade),
    current_version: typeof raw.current_version === "number" ? raw.current_version : null,
    target_version: typeof raw.target_version === "number" ? raw.target_version : 18,
    consent,
    profile_path: typeof raw.profile_path === "string" ? raw.profile_path : "",
    backup_path: typeof raw.backup_path === "string" ? raw.backup_path : null,
  };
}

export async function confirmProfileUpgrade(): Promise<ProfileUpgradeConfirmResult> {
  const raw = (await request("profile.upgrade.confirm", {})) as Record<string, unknown>;
  return {
    upgraded: Boolean(raw.upgraded),
    from: typeof raw.from === "number" ? raw.from : 0,
    to: typeof raw.to === "number" ? raw.to : 18,
    backup: typeof raw.backup === "string" ? raw.backup : null,
  };
}

export async function declineProfileUpgrade(): Promise<void> {
  await request("profile.upgrade.decline", {});
}

const defaultIO: ProfileUpgradeIO = {
  status: getProfileUpgradeStatus,
  confirm: confirmProfileUpgrade,
  decline: declineProfileUpgrade,
};

/**
 * Checks whether the task profile needs a schema upgrade (e.g. schema 17 -> 18)
 * and, when consent is still pending, asks the user for explicit confirmation
 * before Waylode writes a pre-schema backup and opens the profile for writes.
 *
 * Declining records the refusal in the host so the SQLite profile stays
 * untouched and Manvi will not start against it.
 */
export async function ensureProfileUpgradeConsent(
  ask: (prompt: ProfileUpgradePrompt) => Promise<boolean>,
  io: ProfileUpgradeIO = defaultIO,
): Promise<ProfileUpgradeResolution> {
  const status = await io.status();
  if (!status.needs_upgrade) {
    return { allowed: true, upgraded: false, backup: null, status };
  }
  if (status.consent === "approved") {
    const result = await io.confirm();
    return { allowed: true, upgraded: result.upgraded, backup: result.backup, status };
  }
  const from = status.current_version ?? status.target_version - 1;
  const to = status.target_version;
  const backupLine = status.backup_path
    ? `A backup will be written to ${status.backup_path} before any changes are made.`
    : `A pre-schema-${from} backup will be written before any changes are made.`;

  const approved = await ask({
    title: `Upgrade Task Profile (Schema ${from} → ${to})`,
    message:
      `Your Waylode task profile is on schema ${from}, and this build requires schema ${to}. ` +
      `${backupLine} If you decline, the profile will remain untouched at schema ${from} and Manvi will not start against it.`,
    confirmLabel: "Backup & Upgrade",
    cancelLabel: "Keep Schema Untouched",
  });

  if (!approved) {
    await io.decline();
    return {
      allowed: false,
      declined: true,
      message: `Task profile upgrade from schema ${from} to ${to} was declined. The profile remains untouched at schema ${from} and Manvi will not start against it.`,
      status: { ...status, consent: "declined" },
    };
  }

  const result = await io.confirm();
  return {
    allowed: true,
    upgraded: result.upgraded,
    backup: result.backup,
    status: { ...status, needs_upgrade: false, current_version: result.to, consent: "approved" },
  };
}
