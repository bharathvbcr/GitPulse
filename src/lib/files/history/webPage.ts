// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { RemoteInfo } from "../../repos/remotes";

/**
 * The web page of a file as of a commit, for the hosts whose address shape is
 * known. A remote elsewhere gives null: a guessed address would be a dead link.
 */
export function webFilePage(remoteUrl: string, commitId: string, path: string): string | null {
  const url = remoteUrl.trim();
  const match =
    /^(?:https?|ssh|git):\/\/(?:[^@/]*@)?([^/:]+)(?::\d+)?\/(.+)$/i.exec(url) ?? /^(?:[^@/\s]+@)?([^/:\s]+):(?!\/\/)(.+)$/.exec(url);
  if (!match) return null;
  const host = match[1].toLowerCase();
  const repo = match[2].replace(/\/+$/, "").replace(/\.git$/i, "");
  if (!repo.includes("/")) return null;
  const encode = (value: string) => value.split("/").map(encodeURIComponent).join("/");
  const base = `https://${host}/${encode(repo)}`;
  const file = `${commitId}/${encode(path)}`;
  if (host === "github.com") return `${base}/blob/${file}`;
  if (host === "gitlab.com") return `${base}/-/blob/${file}`;
  if (host === "bitbucket.org") return `${base}/src/${file}`;
  if (host === "codeberg.org") return `${base}/src/commit/${file}`;
  return null;
}

/** The default remote's page, or the first remote that has one. */
export function filePageOf(remotes: readonly RemoteInfo[], commitId: string, path: string): string | null {
  const ordered = [...remotes].sort((a, b) => Number(b.is_default) - Number(a.is_default));
  for (const remote of ordered) {
    const page = remote.fetch_url ? webFilePage(remote.fetch_url, commitId, path) : null;
    if (page) return page;
  }
  return null;
}
