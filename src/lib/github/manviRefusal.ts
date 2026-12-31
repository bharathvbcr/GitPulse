// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What a person is told when Manvi refuses a change Waylode would have sent to GitHub. */

import { IpcError, readIpcError } from "../ipc/invoke";
import { toastStore } from "../stores/toastStore";
import { compareHead, pullRequestCreateUrl } from "./compareUrl";
import type { GitHubRemoteOption } from "./types";
import { openWebAddress } from "./webAddress";

/** True of Manvi's own rule and of an organization's, which share their rule names. */
export const MANVI_REFUSED =
  "Manvi refuses this change from Waylode, so nothing was sent. You can make it on GitHub, if your organization allows it.";

/**
 * `branch` as a compare page names it, with the fork's owner where it needs one.
 * Null when the remotes do not say whose repository the branch is in.
 */
export function compareRef(
  branch: string | null,
  remotes: readonly GitHubRemoteOption[] | undefined,
  pushedTo = "origin",
): string | null {
  if (!branch) return null;
  const known = !remotes?.length || (remotes.some((r) => r.selected) && remotes.some((r) => r.name === pushedTo));
  return known ? compareHead(branch, remotes, pushedTo) : null;
}

/** The page of the pull request shown, of the branch's comparison, or for a new issue. */
export function changePage(
  repository: string,
  change: { kind: "issue" } | { kind: "create"; base: string; head?: string | null } | { kind: string; number: number },
): string | null {
  const parts = repository.split("/");
  if (parts.length < 2) return null;
  const repo = `https://${parts.length === 2 ? "github.com/" : ""}${repository}`;
  if ("number" in change) return `${repo}/pull/${change.number}`;
  if ("base" in change) return pullRequestCreateUrl(repo, change.base, change.head ?? "");
  return `${repo}/issues/new`;
}

let shown: string | null = null;

/** Says that Manvi refused, with the way to the page. */
export function offerPage(page: string | null): void {
  if (shown) toastStore.dismiss(shown);
  shown = toastStore.add({
    kind: "error",
    message: MANVI_REFUSED,
    duration: 0,
    ...(page ? { action: { label: "Open on GitHub", onClick: () => openWebAddress(page) } } : {}),
  });
}

/**
 * `error`, or for a Manvi refusal the same error with the message above ahead of
 * its own text, which holds the reason. The host names the rule in the error's
 * detail; any other refusal carries none.
 */
export function explainRefusal(error: unknown, page: string | null): unknown {
  const refused = readIpcError(error);
  const detail = refused?.detail as { manvi_rule?: unknown } | null | undefined;
  if (!refused || typeof detail?.manvi_rule !== "string") return error;
  offerPage(page);
  return new IpcError(refused.kind, `${MANVI_REFUSED}\n\n${refused.message}`, refused.detail);
}
