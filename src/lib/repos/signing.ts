/**
 * Commit signing wire types, SignMode helpers, and local key discovery models.
 *
 * Structs here mirror `src-tauri/src/engine/signing.rs` and `SignMode` in
 * `src-tauri/src/engine/git_writer.rs`.
 */

import type { IdentityScope } from "./gitPreflight";

/** Mirrors `SignMode` in `src-tauri/src/engine/git_writer.rs`. */
export type SignMode = "default" | "sign" | "no_sign";

/** Mirrors `SigningFormat` in `src-tauri/src/engine/signing.rs`. */
export type SigningFormat = "openpgp" | "ssh" | "x509";

/** Mirrors `GitSigningConfig` in `src-tauri/src/engine/signing.rs`. */
export interface GitSigningConfig {
  enabled: boolean;
  format: SigningFormat;
  signing_key: string | null;
  allowed_signers_file: string | null;
  local_enabled: boolean | null;
  local_format: SigningFormat | null;
  local_signing_key: string | null;
  global_enabled: boolean | null;
  global_format: SigningFormat | null;
  global_signing_key: string | null;
}

/** Mirrors `GitSigningConfigUpdate` in `src-tauri/src/engine/signing.rs`. */
export interface GitSigningConfigUpdate {
  scope: IdentityScope;
  enabled: boolean;
  format: SigningFormat;
  signing_key: string | null;
}

/** Mirrors `SigningKeyInfo` in `src-tauri/src/engine/signing.rs`. */
export interface SigningKeyInfo {
  format: SigningFormat;
  key_id: string;
  label: string;
  detail: string;
  source: string;
}

/** Mirrors `SigningKeyInventory` in `src-tauri/src/engine/signing.rs`. */
export interface SigningKeyInventory {
  keys: SigningKeyInfo[];
  gpg_available: boolean;
  ssh_keygen_available: boolean;
  warnings: string[];
}

/** Mirrors `SigningReadinessReport` in `src-tauri/src/engine/signing.rs`. */
export interface SigningReadinessReport {
  ready: boolean;
  format: SigningFormat;
  signing_key: string | null;
  summary: string;
  checks: string[];
}

export function signingFormatLabel(format: SigningFormat): string {
  switch (format) {
    case "openpgp":
      return "GPG";
    case "ssh":
      return "SSH";
    case "x509":
      return "X.509";
  }
}

export function nextSignMode(current: SignMode): SignMode {
  switch (current) {
    case "default":
      return "sign";
    case "sign":
      return "no_sign";
    case "no_sign":
      return "default";
  }
}

export function signModeLabel(mode: SignMode): string {
  switch (mode) {
    case "default":
      return "Sign: Auto";
    case "sign":
      return "Sign: On";
    case "no_sign":
      return "Sign: Off";
  }
}

export function signModeTooltip(mode: SignMode): string {
  switch (mode) {
    case "default":
      return "Follow repository or global commit.gpgsign setting. Click to force signing.";
    case "sign":
      return "Sign this commit (-S). Click to disable signing for this commit.";
    case "no_sign":
      return "Skip signing for this commit (--no-gpg-sign). Click to return to default.";
  }
}

export function keysForFormat(
  inventory: SigningKeyInventory | null,
  format: SigningFormat,
): SigningKeyInfo[] {
  if (!inventory) return [];
  return inventory.keys.filter((k) => k.format === format);
}
