// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The one door to a pull request inside the app: its repository, Work's Remote
 * section, that pull request open. A number is enough, whatever its state: the
 * Remote panel reads one that its open list does not hold on its own.
 */

import { get } from "svelte/store";
import { openExternal } from "../desktop/openExternal";
import { isCaseInsensitiveFs } from "../repos/paths";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import { revealViewUnderDock } from "../terminal/dockExpansion";
import { isSectionOnScreen } from "../views/viewRegistry";
import { dropPullRequestFocus, requestPullRequestFocus, type PullRequestTab } from "./pullRequestFocus";
import { sameCheckoutFamily } from "./pullRequestReads";

export interface OpenPullRequestOptions {
  /** The checkout the number belongs to; the open repository when absent. */
  readonly repoPath?: string | null;
  readonly tab?: PullRequestTab;
  /** Opened in the browser when the app cannot show it (Work's Remote section is turned off). */
  readonly url?: string;
}

async function openOnGitHub(url: string | undefined): Promise<void> {
  if (!url) return;
  try {
    await openExternal(url);
  } catch {
    toastStore.error("Couldn't open the pull request in your browser.");
  }
}

/** The newest call: a repository can take seconds to open, and the click after it wins. */
let latest = 0;

/** True when the app shows it; false when it went to the browser or nowhere. */
export async function openPullRequest(number: number, options: OpenPullRequestOptions = {}): Promise<boolean> {
  const mine = ++latest;
  const paths = { caseInsensitive: isCaseInsensitiveFs() };
  const wanted = options.repoPath || get(repoStore).currentPath;
  if (!wanted) {
    await openOnGitHub(options.url);
    return false;
  }
  const current = get(repoStore).currentPath;
  if (!current || !sameCheckoutFamily(current, wanted, get(repoStore).openTabs, paths)) {
    // Settled before the section switch: `setActiveTab` moves the open epoch,
    // and `openRepo` activates its tab only while that has not moved. The path
    // it hands back is the resolved one, which the panel is keyed by.
    let opened: string | null = null;
    const ok = await repoStore.openRepo(wanted, { onReady: (path) => (opened = path) });
    if (mine !== latest) return false;
    const landed = get(repoStore).currentPath;
    // It opened, but without the call that says the view is as it left it: the
    // reader has gone somewhere else in it meanwhile, and stays there.
    if (ok && opened === null && !get(repoStore).error) return false;
    if (!ok || !landed || !sameCheckoutFamily(landed, opened ?? wanted, get(repoStore).openTabs, paths)) return false;
  }
  const request = requestPullRequestFocus(get(repoStore).currentPath ?? "", number, options.tab);
  if (!request) return false;
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("work", "remote");
  const state = get(repoStore);
  if (isSectionOnScreen(state.activeTab, state.viewSections, "work", "remote")) {
    // A terminal dock expanded over the view would leave it open but unseen.
    revealViewUnderDock();
    return true;
  }
  dropPullRequestFocus(request.seq);
  await openOnGitHub(options.url);
  return false;
}
