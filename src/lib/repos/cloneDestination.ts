// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What the Clone dialog needs around a clone: where to put it, and trusting it. */

import { invoke } from "../ipc/invoke";
import type { InvokeFn } from "../stores/graphStore";
import { isFullyTrusted, type TrustPreview } from "./repositoryTrust";
import { announceTrustGranted } from "./trustExtension";

/** Where a clone would land. Mirrors `CloneDestinationPreview` in `src-tauri/src/engine/git_writer.rs`. */
export interface CloneDestinationPreview {
  resolved_path: string;
  /** Why a clone there would fail, when it would. */
  problem: string | null;
  /** The trusted folder the clone would sit in, which trusts it with no further question. */
  trusted_folder: string | null;
}

export const LAST_CLONE_DIR_KEY = "waylode:last-clone-dir";

type CloneStorage = Pick<Storage, "getItem" | "setItem">;

function browserStorage(): CloneStorage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** The folder a checkout sits in, or null for one with no folder above it. */
export function parentFolder(path: string): string | null {
  const match = /^(.*[\\/])[^\\/]+[\\/]*$/.exec(path.trim());
  if (!match) return null;
  // A root keeps its separator: "C:" names the drive's current folder, not its root.
  const trimmed = match[1].replace(/[\\/]+$/, "");
  return trimmed === "" || /^[A-Za-z]:$/.test(trimmed) ? match[1] : trimmed;
}

/** Remembers the folder a clone was put in, so the next one starts there. */
export function rememberCloneParent(clonedPath: string, storage: CloneStorage | null = browserStorage()): void {
  const parent = parentFolder(clonedPath);
  if (!parent) return;
  try {
    storage?.setItem(LAST_CLONE_DIR_KEY, parent);
  } catch {
    // A full or refused store only costs the next clone its prefill.
  }
}

/** The folder to start a clone in: the last one while it exists, else the backend's default. */
export async function defaultCloneDir(
  invokeFn: InvokeFn = invoke,
  storage: CloneStorage | null = browserStorage(),
): Promise<string> {
  let lastUsed: string | null = null;
  try {
    lastUsed = storage?.getItem(LAST_CLONE_DIR_KEY) ?? null;
  } catch {
    lastUsed = null;
  }
  return (await invokeFn<string | null>("cmd_default_clone_dir", { lastUsed })) ?? "";
}

/**
 * Trusts a repository that was just cloned, for a person who asked for that.
 * The backend shows its native confirmation; declining it rejects. Asks nothing
 * when a trusted folder already covers the clone.
 */
export async function trustClone(path: string, invokeFn: InvokeFn = invoke): Promise<void> {
  const preview = await invokeFn<TrustPreview>("cmd_repository_trust", { repoPath: path });
  if (isFullyTrusted(preview)) return;
  await invokeFn("cmd_grant_repository_trust", { repoPath: preview.path, expectedIdentity: preview.identity });
  announceTrustGranted(preview.path);
}
