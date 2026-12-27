// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Clicking a `#12` in text. A plain click opens the pull request in the app; a
 * modified or middle click opens it in the browser. Either way the webview
 * itself never follows the link.
 */

import { openExternal } from "../desktop/openExternal";
import { tipPullRequestOf } from "../dom/tipText";
import { openPullRequest } from "./openPullRequest";

export function handlePullRequestLink(event: MouseEvent): void {
  const link = event.currentTarget;
  if (!(link instanceof HTMLAnchorElement)) return;
  event.preventDefault();
  event.stopPropagation();
  // The right button also raises `auxclick`; it asks for the context menu.
  if (event.button > 1) return;
  const named = tipPullRequestOf(link);
  if (named && event.button === 0 && !event.metaKey && !event.ctrlKey) {
    void openPullRequest(named.number, { repoPath: named.repoPath, url: link.href });
    return;
  }
  void openExternal(link.href).catch(() => {});
}
