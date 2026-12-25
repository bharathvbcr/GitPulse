// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import Activity from "@lucide/svelte/icons/activity";
import Briefcase from "@lucide/svelte/icons/briefcase";
import ChartNoAxesCombined from "@lucide/svelte/icons/chart-no-axes-combined";
import Cloud from "@lucide/svelte/icons/cloud";
import CodeXml from "@lucide/svelte/icons/code-xml";
import FileDiff from "@lucide/svelte/icons/file-diff";
import FolderTree from "@lucide/svelte/icons/folder-tree";
import GitCommitHorizontal from "@lucide/svelte/icons/git-commit-horizontal";
import GitGraph from "@lucide/svelte/icons/git-graph";
import HardDrive from "@lucide/svelte/icons/hard-drive";
import HeartPulse from "@lucide/svelte/icons/heart-pulse";
import LayoutDashboard from "@lucide/svelte/icons/layout-dashboard";
import MessagesSquare from "@lucide/svelte/icons/messages-square";
import ListChecks from "@lucide/svelte/icons/list-checks";
import Network from "@lucide/svelte/icons/network";
import Search from "@lucide/svelte/icons/search";
import TestTube from "@lucide/svelte/icons/test-tube";
import type { ViewTab } from "../repos/persist";

/**
 * The header switcher draws each view as an icon pill and each section as an
 * icon button, so every destination in the view catalog needs a glyph.
 *
 * Kept beside the catalog rather than in it: `viewRegistry` is read by the
 * native menu, the palette and plain-Node tests that have no use for Svelte
 * components. Keyed by the catalog's own ids, so `viewIcons.test.ts` can
 * require one icon per registered view and section, and a section added to the
 * catalog without one fails there instead of rendering a blank button.
 */
export type ViewIcon = typeof Search;

export const VIEW_ICONS: Readonly<Record<ViewTab, ViewIcon>> = {
  work: Briefcase,
  mavi: MessagesSquare,
  code: CodeXml,
  history: GitCommitHorizontal,
  insights: ChartNoAxesCombined,
};

export const SECTION_ICONS: Readonly<Record<ViewTab, Readonly<Record<string, ViewIcon>>>> = {
  work: {
    overview: LayoutDashboard,
    remote: Cloud,
    tasks: ListChecks,
  },
  mavi: {},
  code: {
    explorer: FolderTree,
    map: Network,
  },
  history: {
    graph: GitGraph,
    diff: FileDiff,
  },
  insights: {
    pulse: Activity,
    coverage: TestTube,
    health: HeartPulse,
    storage: HardDrive,
  },
};

/** A section's glyph; the view's own glyph for an id the map does not know. */
export function sectionIcon(view: ViewTab, section: string): ViewIcon {
  return SECTION_ICONS[view][section] ?? VIEW_ICONS[view];
}
