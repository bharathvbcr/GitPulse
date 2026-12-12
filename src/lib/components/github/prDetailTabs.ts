import type { MountLoader } from "../LazyMount.svelte";
import type { PullRequestDetail } from "../../github/types";

/**
 * Context passed to a tab's label function so dynamic counts (such as changed
 * files, unresolved threads, or failing checks) render without hardcoding
 * feature-specific tab branches inside `PullRequestDetail.svelte`.
 */
export interface PrDetailTabLabelContext {
  detail: PullRequestDetail;
}

/**
 * Declarative registration entry for a pull-request detail tab.
 *
 * `loader` must be a stable module-scope dynamic import so `LazyMount` caches
 * the resolved component by loader identity instead of remounting on render.
 */
export interface PrDetailTabDefinition {
  id: string;
  label: (ctx: PrDetailTabLabelContext) => string;
  loader: MountLoader;
  /** Lower values appear earlier in the tab bar; ties preserve registration order. */
  order: number;
}

const loadOverviewTab: MountLoader = () => import("./PullRequestOverviewTab.svelte");
const loadFilesTab: MountLoader = () => import("./PullRequestFilesTab.svelte");

/** Built-in PR detail tabs shipped on `main`. */
export const PR_DETAIL_TABS: readonly PrDetailTabDefinition[] = [
  {
    id: "overview",
    label: () => "Overview",
    loader: loadOverviewTab,
    order: 10,
  },
  {
    id: "files",
    label: ({ detail }) => `Files (${detail.changed_files})`,
    loader: loadFilesTab,
    order: 20,
  },
];

/**
 * Merges the built-in tab registry with optional extension tabs (such as
 * conversations or checks), deduplicating by `id` (later entries override
 * earlier ones) and sorting stably by `order`.
 */
export function resolvePrDetailTabs(
  extraTabs: readonly PrDetailTabDefinition[] = [],
  baseTabs: readonly PrDetailTabDefinition[] = PR_DETAIL_TABS,
): PrDetailTabDefinition[] {
  const byId = new Map<string, { tab: PrDetailTabDefinition; index: number }>();
  let index = 0;
  for (const tab of [...baseTabs, ...extraTabs]) {
    byId.set(tab.id, { tab, index: index++ });
  }
  return [...byId.values()]
    .sort((a, b) => a.tab.order - b.tab.order || a.index - b.index)
    .map((entry) => entry.tab);
}
