import { writable } from "svelte/store";
import {
  createDefaultCommitGraphFilter,
  datePresetRange,
  type CommitGraphFilter,
  type CommitGraphFilterInput,
  type CommitSearchScope,
  type CommitSignatureFilter,
  type CommitTopology,
  type FacetChip,
} from "../graph/commitFilter";

export {
  activeFacetChips,
  countActiveFacets,
  createDefaultCommitGraphFilter,
  DATE_PRESET_DAYS,
  datePresetRange,
  formatLocalDateISO,
  hasActiveCommitFilter,
  normalizeCommitGraphFilterInput,
  parseFilterDateBound,
  SEARCH_SCOPE_OPTIONS,
  serializeCommitGraphFilterKey,
  SIGNATURE_OPTIONS,
  summarizeStandingFilter,
  TOPOLOGY_OPTIONS,
  validateCommitGraphFilter,
  type CommitGraphFilter,
  type CommitGraphFilterInput,
  type CommitSearchScope,
  type CommitSignatureFilter,
  type CommitTopology,
  type FacetChip,
  type FacetChipKind,
  type FilterValidationErrors,
  type FilterValidationResult,
} from "../graph/commitFilter";

/**
 * Structured commit-graph filter state. `searchQuery` is kept in lockstep with
 * `text` so existing consumers (PageSearch, ReflogViewer, tab persistence, and
 * unit tests) continue reading `searchQuery` without drift while structured
 * consumers read `text` and every facet directly.
 */
export interface FilterState extends CommitGraphFilter {
  searchQuery: string;
}

function initialState(): FilterState {
  const base = createDefaultCommitGraphFilter();
  return {
    ...base,
    searchQuery: base.text,
  };
}

function normalizeEntry(raw: string): string {
  return raw.trim();
}

function normalizeList(items: readonly string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of items) {
    const trimmed = normalizeEntry(item);
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

function normalizeDateField(value: string | null | undefined): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

export function createFilterStore() {
  const { subscribe, set, update } = writable<FilterState>(initialState());

  const setText = (query: string) =>
    update((s) => ({ ...s, text: query, searchQuery: query }));

  return {
    subscribe,
    setSearch: setText,
    setText,
    setSearchScope: (searchScope: CommitSearchScope) =>
      update((s) => ({ ...s, searchScope })),
    setRegex: (regex: boolean) => update((s) => ({ ...s, regex })),
    setCaseSensitive: (caseSensitive: boolean) =>
      update((s) => ({ ...s, caseSensitive })),
    setAuthors: (authors: readonly string[]) =>
      update((s) => ({ ...s, authors: normalizeList(authors) })),
    addAuthor: (author: string) =>
      update((s) => {
        const trimmed = normalizeEntry(author);
        if (!trimmed || s.authors.includes(trimmed)) return s;
        return { ...s, authors: [...s.authors, trimmed] };
      }),
    removeAuthor: (author: string) =>
      update((s) => ({
        ...s,
        authors: s.authors.filter((item) => item !== author),
      })),
    setPaths: (paths: readonly string[]) =>
      update((s) => ({ ...s, paths: normalizeList(paths) })),
    addPath: (path: string) =>
      update((s) => {
        const trimmed = normalizeEntry(path);
        if (!trimmed || s.paths.includes(trimmed)) return s;
        return { ...s, paths: [...s.paths, trimmed] };
      }),
    removePath: (path: string) =>
      update((s) => ({
        ...s,
        paths: s.paths.filter((item) => item !== path),
      })),
    setDateFrom: (dateFrom: string | null) =>
      update((s) => ({ ...s, dateFrom: normalizeDateField(dateFrom) })),
    setDateTo: (dateTo: string | null) =>
      update((s) => ({ ...s, dateTo: normalizeDateField(dateTo) })),
    setDateRange: (dateFrom: string | null, dateTo: string | null) =>
      update((s) => ({
        ...s,
        dateFrom: normalizeDateField(dateFrom),
        dateTo: normalizeDateField(dateTo),
      })),
    applyDatePresetDays: (days: number, now?: Date) =>
      update((s) => {
        const { dateFrom, dateTo } = datePresetRange(days, now);
        return { ...s, dateFrom, dateTo };
      }),
    setTopology: (topology: CommitTopology) =>
      update((s) => ({ ...s, topology })),
    setSignature: (signature: CommitSignatureFilter) =>
      update((s) => ({ ...s, signature })),
    selectBranch: (branch: string | null) =>
      update((s) => ({ ...s, selectedBranch: branch })),
    setFilter: (patch: Partial<CommitGraphFilterInput & { selectedBranch: string | null }>) =>
      update((s) => {
        const nextText = patch.text !== undefined ? patch.text : s.text;
        return {
          ...s,
          ...patch,
          text: nextText,
          searchQuery: nextText,
          authors:
            patch.authors !== undefined ? normalizeList(patch.authors) : s.authors,
          paths: patch.paths !== undefined ? normalizeList(patch.paths) : s.paths,
          dateFrom:
            patch.dateFrom !== undefined
              ? normalizeDateField(patch.dateFrom)
              : s.dateFrom,
          dateTo:
            patch.dateTo !== undefined ? normalizeDateField(patch.dateTo) : s.dateTo,
        };
      }),
    removeFacetChip: (chip: FacetChip) =>
      update((s) => {
        switch (chip.kind) {
          case "dateRange":
            return { ...s, dateFrom: null, dateTo: null };
          case "topology":
            return { ...s, topology: "all" };
          case "searchScope":
            return { ...s, searchScope: "summary" };
          case "regex":
            return { ...s, regex: false };
          case "caseSensitive":
            return { ...s, caseSensitive: false };
          case "signature":
            return { ...s, signature: "any" };
          case "author":
            return {
              ...s,
              authors: s.authors.filter((a) => a !== chip.value),
            };
          case "path":
            return {
              ...s,
              paths: s.paths.filter((p) => p !== chip.value),
            };
          case "branch":
            return { ...s, selectedBranch: null };
          default:
            return s;
        }
      }),
    resetFacets: () =>
      update((s) => ({
        ...initialState(),
        text: s.text,
        searchQuery: s.text,
        selectedBranch: s.selectedBranch,
      })),
    clear: () => set(initialState()),
  };
}

export const filterStore = createFilterStore();
