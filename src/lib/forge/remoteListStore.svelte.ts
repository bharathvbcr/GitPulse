import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import { formatError } from "../ui/formatError";
import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";
import {
  listForgeIssues,
  listForgePipelines,
  listForgePullRequests,
  type ForgeIssue,
  type ForgeListPage,
  type ForgePageQuery,
  type ForgePipelineRun,
  type ForgePullRequest,
  type ForgeRepoRef,
} from "./client";

export type ForgeResourceKind = "pull_requests" | "issues" | "pipelines";

export interface ForgeResourceItemMap {
  pull_requests: ForgePullRequest;
  issues: ForgeIssue;
  pipelines: ForgePipelineRun;
}

export interface RemoteListSection<T> {
  items: T[];
  totalCount: number | null;
  hasMore: boolean;
  nextCursor: string | null;
  truncated: boolean;
  pagesLoaded: number;
  loading: boolean;
  loadingMore: boolean;
  loaded: boolean;
  error: string | null;
  expanded: boolean;
}

export interface ForgeRemoteListDeps {
  listPullRequests?: (
    repo: ForgeRepoRef,
    query?: ForgePageQuery,
  ) => Promise<ForgeListPage<ForgePullRequest>>;
  listIssues?: (
    repo: ForgeRepoRef,
    query?: ForgePageQuery,
  ) => Promise<ForgeListPage<ForgeIssue>>;
  listPipelines?: (
    repo: ForgeRepoRef,
    query?: ForgePageQuery,
  ) => Promise<ForgeListPage<ForgePipelineRun>>;
}

export const DEFAULT_PAGE_SIZES: Record<ForgeResourceKind, number> = {
  pull_requests: 30,
  issues: 30,
  pipelines: 20,
};

function createEmptySection<T>(): RemoteListSection<T> {
  return {
    items: [],
    totalCount: null,
    hasMore: false,
    nextCursor: null,
    truncated: false,
    pagesLoaded: 0,
    loading: false,
    loadingMore: false,
    loaded: false,
    error: null,
    expanded: false,
  };
}

function itemKey(kind: ForgeResourceKind, item: ForgePullRequest | ForgeIssue | ForgePipelineRun): number {
  if (kind === "pipelines") {
    return (item as ForgePipelineRun).id;
  }
  return (item as ForgePullRequest | ForgeIssue).number;
}

function appendUniqueItems<K extends ForgeResourceKind>(
  kind: K,
  existing: readonly ForgeResourceItemMap[K][],
  incoming: readonly ForgeResourceItemMap[K][],
): ForgeResourceItemMap[K][] {
  if (existing.length === 0) return [...incoming];
  const seen = new Set(existing.map((entry) => itemKey(kind, entry)));
  const merged = [...existing];
  for (const entry of incoming) {
    const key = itemKey(kind, entry);
    if (!seen.has(key)) {
      seen.add(key);
      merged.push(entry);
    }
  }
  return merged;
}

/**
 * Formats the tab header count badge for a section:
 * - exact upstream total when known (`142`)
 * - loaded count + `+` when upstream omitted total but more pages exist (`30+`)
 * - loaded count when the full list is loaded (`12`)
 * - `null` before the section has loaded
 */
export function formatRemoteTabCount<T>(section: RemoteListSection<T>): string | null {
  if (section.totalCount !== null) {
    return section.totalCount.toLocaleString();
  }
  if (!section.loaded) return null;
  if (section.hasMore || section.truncated) {
    return `${section.items.length.toLocaleString()}+`;
  }
  return section.items.length.toLocaleString();
}

/**
 * Formats the slim status line above the bounded list (e.g.
 * `Showing 5 of 30 loaded (142 total)`).
 */
export function formatRemoteSectionStatus<T>(
  section: RemoteListSection<T>,
  previewRows = LIST_PREVIEW_ROWS,
): string {
  const loaded = section.items.length;
  const shown = previewSlice(section.items, section.expanded, previewRows).length;
  if (section.loading && !section.loaded) {
    return "Loading page 1…";
  }
  if (!section.loaded) {
    return "Not loaded yet";
  }
  if (loaded === 0) {
    if (section.totalCount !== null && section.totalCount > 0) {
      return `Showing 0 of ${section.totalCount.toLocaleString()} total`;
    }
    return "No items found";
  }
  const base =
    shown < loaded
      ? `Showing ${shown.toLocaleString()} of ${loaded.toLocaleString()} loaded`
      : `Showing ${loaded.toLocaleString()} loaded`;
  if (section.totalCount !== null) {
    return `${base} (${section.totalCount.toLocaleString()} total)`;
  }
  if (section.hasMore || section.truncated) {
    return `${base} (more available)`;
  }
  return base;
}

/**
 * Formats the `Load more` pagination button label with remaining count when
 * the upstream total is known (e.g. `Load next 30 (112 more)`).
 */
export function formatLoadMoreLabel<T>(
  section: RemoteListSection<T>,
  pageSize: number,
): string {
  if (section.loadingMore) {
    return "Loading more…";
  }
  if (section.totalCount !== null && section.totalCount > section.items.length) {
    const remaining = section.totalCount - section.items.length;
    const nextBatch = Math.min(pageSize, remaining);
    return `Load next ${nextBatch.toLocaleString()} (${remaining.toLocaleString()} more)`;
  }
  return "Load more";
}

/**
 * Shared Svelte 5 remote list pagination store for GitLab and Bitbucket
 * resources (`pull_requests`, `issues`, `pipelines`).
 *
 * Uses `createAsyncGuard` so switching repositories or starting a fresh reload
 * cancels any in-flight page responses, and tracks `LIST_PREVIEW_ROWS` collapse
 * state independently per resource tab.
 */
export function createForgeRemoteListStore(deps: ForgeRemoteListDeps = {}) {
  const fetchers = {
    pull_requests: deps.listPullRequests ?? listForgePullRequests,
    issues: deps.listIssues ?? listForgeIssues,
    pipelines: deps.listPipelines ?? listForgePipelines,
  };

  let repo = $state<ForgeRepoRef | null>(null);
  let activeTab = $state<ForgeResourceKind>("pull_requests");
  let pullRequests = $state<RemoteListSection<ForgePullRequest>>(createEmptySection());
  let issues = $state<RemoteListSection<ForgeIssue>>(createEmptySection());
  let pipelines = $state<RemoteListSection<ForgePipelineRun>>(createEmptySection());

  let repoGuard: AsyncGuard = createAsyncGuard();
  const sectionGuards: Record<ForgeResourceKind, AsyncGuard> = {
    pull_requests: createAsyncGuard(),
    issues: createAsyncGuard(),
    pipelines: createAsyncGuard(),
  };

  function getSection<K extends ForgeResourceKind>(kind: K): RemoteListSection<ForgeResourceItemMap[K]> {
    switch (kind) {
      case "pull_requests":
        return pullRequests as RemoteListSection<ForgeResourceItemMap[K]>;
      case "issues":
        return issues as RemoteListSection<ForgeResourceItemMap[K]>;
      case "pipelines":
        return pipelines as RemoteListSection<ForgeResourceItemMap[K]>;
    }
  }

  function setSection<K extends ForgeResourceKind>(
    kind: K,
    next: RemoteListSection<ForgeResourceItemMap[K]>,
  ): void {
    switch (kind) {
      case "pull_requests":
        pullRequests = next as RemoteListSection<ForgePullRequest>;
        break;
      case "issues":
        issues = next as RemoteListSection<ForgeIssue>;
        break;
      case "pipelines":
        pipelines = next as RemoteListSection<ForgePipelineRun>;
        break;
    }
  }

  function cancelAllGuards(): void {
    repoGuard.cancel();
    sectionGuards.pull_requests.cancel();
    sectionGuards.issues.cancel();
    sectionGuards.pipelines.cancel();
  }

  function resetSections(): void {
    pullRequests = createEmptySection();
    issues = createEmptySection();
    pipelines = createEmptySection();
  }

  function setRepo(nextRepo: ForgeRepoRef | null): void {
    cancelAllGuards();
    repoGuard = createAsyncGuard();
    sectionGuards.pull_requests = createAsyncGuard();
    sectionGuards.issues = createAsyncGuard();
    sectionGuards.pipelines = createAsyncGuard();
    repo = nextRepo;
    resetSections();
  }

  async function loadFirstPage<K extends ForgeResourceKind>(
    kind: K,
    perPage = DEFAULT_PAGE_SIZES[kind],
  ): Promise<void> {
    const targetRepo = repo;
    if (!targetRepo) return;

    sectionGuards[kind].cancel();
    const requestGuard = createAsyncGuard();
    sectionGuards[kind] = requestGuard;
    const currentRepoGuard = repoGuard;

    const prev = getSection(kind);
    setSection(kind, {
      ...prev,
      loading: true,
      loadingMore: false,
      error: null,
    });

    try {
      const fetcher = fetchers[kind] as (
        r: ForgeRepoRef,
        q?: ForgePageQuery,
      ) => Promise<ForgeListPage<ForgeResourceItemMap[K]>>;
      const page = await fetcher(targetRepo, { per_page: perPage });
      if (!currentRepoGuard.isLive() || !requestGuard.isLive()) return;

      setSection(kind, {
        items: [...page.items],
        totalCount: page.total_count,
        hasMore: page.has_more,
        nextCursor: page.next_cursor,
        truncated: page.truncated,
        pagesLoaded: 1,
        loading: false,
        loadingMore: false,
        loaded: true,
        error: null,
        expanded: false,
      });
    } catch (err) {
      if (!currentRepoGuard.isLive() || !requestGuard.isLive()) return;
      const latest = getSection(kind);
      setSection(kind, {
        ...latest,
        loading: false,
        loadingMore: false,
        error: formatError(err),
      });
    }
  }

  async function loadMore<K extends ForgeResourceKind>(
    kind: K,
    perPage = DEFAULT_PAGE_SIZES[kind],
  ): Promise<void> {
    const targetRepo = repo;
    if (!targetRepo) return;

    const current = getSection(kind);
    if (current.loading || current.loadingMore || !current.hasMore || !current.nextCursor) {
      return;
    }

    sectionGuards[kind].cancel();
    const requestGuard = createAsyncGuard();
    sectionGuards[kind] = requestGuard;
    const currentRepoGuard = repoGuard;

    setSection(kind, {
      ...current,
      loadingMore: true,
      error: null,
    });

    try {
      const fetcher = fetchers[kind] as (
        r: ForgeRepoRef,
        q?: ForgePageQuery,
      ) => Promise<ForgeListPage<ForgeResourceItemMap[K]>>;
      const page = await fetcher(targetRepo, {
        cursor: current.nextCursor,
        per_page: perPage,
      });
      if (!currentRepoGuard.isLive() || !requestGuard.isLive()) return;

      const latest = getSection(kind);
      const mergedItems = appendUniqueItems(kind, latest.items, page.items);
      setSection(kind, {
        ...latest,
        items: mergedItems,
        totalCount: page.total_count ?? latest.totalCount,
        hasMore: page.has_more,
        nextCursor: page.next_cursor,
        truncated: page.truncated,
        pagesLoaded: latest.pagesLoaded + 1,
        loading: false,
        loadingMore: false,
        loaded: true,
        error: null,
      });
    } catch (err) {
      if (!currentRepoGuard.isLive() || !requestGuard.isLive()) return;
      const latest = getSection(kind);
      setSection(kind, {
        ...latest,
        loading: false,
        loadingMore: false,
        error: formatError(err),
      });
    }
  }

  async function selectRepo(
    nextRepo: ForgeRepoRef,
    initialTab: ForgeResourceKind = activeTab,
  ): Promise<void> {
    setRepo(nextRepo);
    activeTab = initialTab;
    await loadFirstPage(initialTab);
  }

  async function setActiveTab(kind: ForgeResourceKind): Promise<void> {
    activeTab = kind;
    const section = getSection(kind);
    if (repo && !section.loaded && !section.loading && !section.error) {
      await loadFirstPage(kind);
    }
  }

  async function retry(kind: ForgeResourceKind): Promise<void> {
    const section = getSection(kind);
    if (section.loaded && section.hasMore && section.nextCursor) {
      await loadMore(kind);
    } else {
      await loadFirstPage(kind);
    }
  }

  function setExpanded(kind: ForgeResourceKind, expanded: boolean): void {
    const section = getSection(kind);
    setSection(kind, { ...section, expanded });
  }

  function visibleItems<K extends ForgeResourceKind>(
    kind: K,
    previewRows = LIST_PREVIEW_ROWS,
  ): ForgeResourceItemMap[K][] {
    const section = getSection(kind);
    return previewSlice(section.items, section.expanded, previewRows);
  }

  function dispose(): void {
    cancelAllGuards();
  }

  return {
    get repo() {
      return repo;
    },
    get activeTab() {
      return activeTab;
    },
    get pullRequests() {
      return pullRequests;
    },
    get issues() {
      return issues;
    },
    get pipelines() {
      return pipelines;
    },
    get isBusy() {
      return (
        pullRequests.loading ||
        pullRequests.loadingMore ||
        issues.loading ||
        issues.loadingMore ||
        pipelines.loading ||
        pipelines.loadingMore
      );
    },
    getSection,
    setRepo,
    selectRepo,
    setActiveTab,
    loadFirstPage,
    loadMore,
    retry,
    setExpanded,
    visibleItems,
    dispose,
  };
}

export type ForgeRemoteListStore = ReturnType<typeof createForgeRemoteListStore>;
