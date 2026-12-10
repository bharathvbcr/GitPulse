/**
 * Typed structured commit-graph filter model, validation, canonicalization,
 * and chip/summary helpers.
 *
 * The three enum union types (`CommitSearchScope`, `CommitTopology`,
 * `CommitSignatureFilter`) mirror the identically-named serde enums in
 * `src-tauri/src/analyzer/filter.rs` (`#[serde(rename_all = "camelCase")]`),
 * pinned in both directions by `scripts/enum-variant-contract.test.ts`.
 */

export type CommitSearchScope =
  | "summary"
  | "message"
  | "pickaxeLiteral"
  | "pickaxeRegex";

export type CommitTopology = "all" | "firstParent" | "noMerges" | "mergesOnly";

export type CommitSignatureFilter = "any" | "good" | "bad" | "unsigned";

/**
 * Wire shape accepted by `cmd_get_commit_graph` (`CommitGraphFilterInput` in
 * `src-tauri/src/analyzer/filter.rs`). Branch selection is carried separately
 * in `revision`, so this type holds every commit-history facet pushed down to
 * `git log`.
 */
export interface CommitGraphFilterInput {
  text: string;
  searchScope: CommitSearchScope;
  regex: boolean;
  caseSensitive: boolean;
  authors: string[];
  paths: string[];
  dateFrom: string | null;
  dateTo: string | null;
  topology: CommitTopology;
  signature: CommitSignatureFilter;
}

/** Full UI filter state, including branch selection. */
export interface CommitGraphFilter extends CommitGraphFilterInput {
  selectedBranch: string | null;
}

export interface FilterValidationErrors {
  text?: string;
  dateFrom?: string;
  dateTo?: string;
  dateRange?: string;
}

export interface FilterValidationResult {
  valid: boolean;
  fields: FilterValidationErrors;
}

export type FacetChipKind =
  | "dateRange"
  | "topology"
  | "searchScope"
  | "regex"
  | "caseSensitive"
  | "author"
  | "path"
  | "signature"
  | "branch";

export interface FacetChip {
  id: string;
  kind: FacetChipKind;
  label: string;
  value?: string;
}

export const SEARCH_SCOPE_OPTIONS: ReadonlyArray<{
  value: CommitSearchScope;
  label: string;
  shortLabel: string;
}> = [
  { value: "summary", label: "Summary", shortLabel: "Summary" },
  { value: "message", label: "Full message", shortLabel: "Full message" },
  { value: "pickaxeLiteral", label: "Diff (-S)", shortLabel: "Diff -S" },
  { value: "pickaxeRegex", label: "Diff regex (-G)", shortLabel: "Diff -G" },
];

export const TOPOLOGY_OPTIONS: ReadonlyArray<{
  value: CommitTopology;
  label: string;
}> = [
  { value: "all", label: "All" },
  { value: "firstParent", label: "First-parent" },
  { value: "noMerges", label: "No merges" },
  { value: "mergesOnly", label: "Merges only" },
];

export const SIGNATURE_OPTIONS: ReadonlyArray<{
  value: CommitSignatureFilter;
  label: string;
}> = [
  { value: "any", label: "Any signature" },
  { value: "good", label: "Verified" },
  { value: "bad", label: "Bad / invalid" },
  { value: "unsigned", label: "Unsigned" },
];

export const DATE_PRESET_DAYS = [7, 14, 30, 90] as const;

export function createDefaultCommitGraphFilter(): CommitGraphFilter {
  return {
    text: "",
    searchScope: "summary",
    regex: false,
    caseSensitive: false,
    authors: [],
    paths: [],
    dateFrom: null,
    dateTo: null,
    topology: "all",
    signature: "any",
    selectedBranch: null,
  };
}

/** Formats a Date as a local calendar date `YYYY-MM-DD`. */
export function formatLocalDateISO(date: Date): string {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

/** Returns `[dateFrom, dateTo]` for the last `days` local calendar days ending today. */
export function datePresetRange(
  days: number,
  now: Date = new Date(),
): { dateFrom: string; dateTo: string } {
  const end = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  const start = new Date(end);
  start.setDate(start.getDate() - Math.max(0, days - 1));
  return {
    dateFrom: formatLocalDateISO(start),
    dateTo: formatLocalDateISO(end),
  };
}

const YMD_RE = /^(\d{4})-(\d{2})-(\d{2})$/;
const ISO_TS_RE =
  /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/;

function isValidCalendarDate(year: number, month: number, day: number): boolean {
  if (year < 1970 || year > 9999 || month < 1 || month > 12 || day < 1) {
    return false;
  }
  const check = new Date(Date.UTC(year, month - 1, day));
  return (
    check.getUTCFullYear() === year &&
    check.getUTCMonth() === month - 1 &&
    check.getUTCDate() === day
  );
}

/**
 * Parses a filter date (`YYYY-MM-DD` or ISO-8601 timestamp) into a comparable
 * epoch millisecond value (start or end of day for bare calendar dates), or
 * returns `null` if invalid.
 */
export function parseFilterDateBound(
  raw: string,
  bound: "start" | "end",
): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const ymd = YMD_RE.exec(trimmed);
  if (ymd) {
    const year = Number(ymd[1]);
    const month = Number(ymd[2]);
    const day = Number(ymd[3]);
    if (!isValidCalendarDate(year, month, day)) return null;
    const dt =
      bound === "start"
        ? new Date(year, month - 1, day, 0, 0, 0, 0)
        : new Date(year, month - 1, day, 23, 59, 59, 999);
    const ms = dt.getTime();
    return Number.isFinite(ms) ? ms : null;
  }
  const iso = ISO_TS_RE.exec(trimmed);
  if (iso) {
    const year = Number(iso[1]);
    const month = Number(iso[2]);
    const day = Number(iso[3]);
    if (!isValidCalendarDate(year, month, day)) return null;
    const ms = Date.parse(trimmed);
    return Number.isFinite(ms) ? ms : null;
  }
  return null;
}

/**
 * Client-side validation mirroring `CommitGraphFilterInput::validate` in Rust.
 * Allows the UI to show immediate inline errors and skip spawning `git log`
 * while a regex is malformed or `dateTo` precedes `dateFrom`.
 */
export function validateCommitGraphFilter(
  filter: Pick<
    CommitGraphFilterInput,
    "text" | "searchScope" | "regex" | "dateFrom" | "dateTo"
  >,
): FilterValidationResult {
  const fields: FilterValidationErrors = {};
  const text = filter.text.trim();
  const usesRegex = filter.regex || filter.searchScope === "pickaxeRegex";

  if (text.length > 0 && usesRegex) {
    try {
      new RegExp(text);
    } catch (err) {
      fields.text =
        err instanceof Error
          ? `Invalid regular expression: ${err.message}`
          : "Invalid regular expression";
    }
  }

  let fromMs: number | null = null;
  let toMs: number | null = null;

  if (filter.dateFrom && filter.dateFrom.trim().length > 0) {
    fromMs = parseFilterDateBound(filter.dateFrom, "start");
    if (fromMs === null) {
      fields.dateFrom = "Enter a valid start date (YYYY-MM-DD).";
    }
  }

  if (filter.dateTo && filter.dateTo.trim().length > 0) {
    toMs = parseFilterDateBound(filter.dateTo, "end");
    if (toMs === null) {
      fields.dateTo = "Enter a valid end date (YYYY-MM-DD).";
    }
  }

  if (fromMs !== null && toMs !== null && toMs < fromMs) {
    fields.dateRange = "End date must be on or after the start date.";
  }

  return {
    valid: Object.keys(fields).length === 0,
    fields,
  };
}

function normalizeStringList(items: readonly string[] | undefined): string[] {
  if (!items || items.length === 0) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of items) {
    const trimmed = raw.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

/**
 * Canonicalizes a structured filter for IPC transport. Returns `null` when
 * every facet is at its default/empty state so unfiltered requests stay on
 * the backend's plain-view fast path.
 */
export function normalizeCommitGraphFilterInput(
  filter: Partial<CommitGraphFilterInput> | null | undefined,
): CommitGraphFilterInput | null {
  if (!filter) return null;
  const text = typeof filter.text === "string" ? filter.text.trim() : "";
  const searchScope: CommitSearchScope = filter.searchScope ?? "summary";
  const regex = filter.regex === true;
  const caseSensitive = filter.caseSensitive === true;
  const authors = normalizeStringList(filter.authors);
  const paths = normalizeStringList(filter.paths);
  const dateFrom =
    typeof filter.dateFrom === "string" && filter.dateFrom.trim().length > 0
      ? filter.dateFrom.trim()
      : null;
  const dateTo =
    typeof filter.dateTo === "string" && filter.dateTo.trim().length > 0
      ? filter.dateTo.trim()
      : null;
  const topology: CommitTopology = filter.topology ?? "all";
  const signature: CommitSignatureFilter = filter.signature ?? "any";

  const isDefault =
    text === "" &&
    searchScope === "summary" &&
    !regex &&
    !caseSensitive &&
    authors.length === 0 &&
    paths.length === 0 &&
    dateFrom === null &&
    dateTo === null &&
    topology === "all" &&
    signature === "any";

  if (isDefault) return null;

  return {
    text,
    searchScope,
    regex,
    caseSensitive,
    authors,
    paths,
    dateFrom,
    dateTo,
    topology,
    signature,
  };
}

/**
 * Stable canonical string key for a structured filter, used by
 * `graphRequestKey`, `graphStore`'s cache comparison, and `CommitTable`'s
 * scroll-reset signature. Returns `""` when all facets are at default.
 */
export function serializeCommitGraphFilterKey(
  filter: Partial<CommitGraphFilterInput> | null | undefined,
): string {
  const normalized = normalizeCommitGraphFilterInput(filter);
  if (!normalized) return "";
  return JSON.stringify([
    normalized.text,
    normalized.searchScope,
    normalized.regex,
    normalized.caseSensitive,
    normalized.authors,
    normalized.paths,
    normalized.dateFrom,
    normalized.dateTo,
    normalized.topology,
    normalized.signature,
  ]);
}

/**
 * Counts active advanced facets (used for the `Filters` toggle badge).
 * Counts date range as 1 when either bound is set, each author chip, each
 * path chip, non-default topology, non-default signature, non-default search
 * scope, regex toggle, and case-sensitive toggle.
 */
export function countActiveFacets(
  filter: Pick<
    CommitGraphFilterInput,
    | "searchScope"
    | "regex"
    | "caseSensitive"
    | "authors"
    | "paths"
    | "dateFrom"
    | "dateTo"
    | "topology"
    | "signature"
  >,
): number {
  let count = 0;
  if (filter.dateFrom || filter.dateTo) count += 1;
  if (filter.topology !== "all") count += 1;
  if (filter.searchScope !== "summary") count += 1;
  if (filter.regex) count += 1;
  if (filter.caseSensitive) count += 1;
  if (filter.signature !== "any") count += 1;
  count += filter.authors.length;
  count += filter.paths.length;
  return count;
}

/** True when any filter facet, free-text search, or branch selection is active. */
export function hasActiveCommitFilter(filter: CommitGraphFilter): boolean {
  return (
    filter.text.trim().length > 0 ||
    filter.selectedBranch !== null ||
    countActiveFacets(filter) > 0
  );
}

function labelForScope(scope: CommitSearchScope): string {
  return (
    SEARCH_SCOPE_OPTIONS.find((opt) => opt.value === scope)?.shortLabel ?? scope
  );
}

function labelForTopology(topology: CommitTopology): string {
  return (
    TOPOLOGY_OPTIONS.find((opt) => opt.value === topology)?.label ?? topology
  );
}

function labelForSignature(signature: CommitSignatureFilter): string {
  return (
    SIGNATURE_OPTIONS.find((opt) => opt.value === signature)?.label ?? signature
  );
}

/**
 * Produces removable summary chips for all active structured facets (so users
 * see active filters even when the facet drawer is collapsed).
 */
export function activeFacetChips(filter: CommitGraphFilter): FacetChip[] {
  const chips: FacetChip[] = [];

  if (filter.dateFrom || filter.dateTo) {
    let label: string;
    if (filter.dateFrom && filter.dateTo) {
      label =
        filter.dateFrom === filter.dateTo
          ? `Date: ${filter.dateFrom}`
          : `Date: ${filter.dateFrom} → ${filter.dateTo}`;
    } else if (filter.dateFrom) {
      label = `From: ${filter.dateFrom}`;
    } else {
      label = `Until: ${filter.dateTo}`;
    }
    chips.push({ id: "dateRange", kind: "dateRange", label });
  }

  if (filter.topology !== "all") {
    chips.push({
      id: "topology",
      kind: "topology",
      label: `Topology: ${labelForTopology(filter.topology)}`,
    });
  }

  if (filter.searchScope !== "summary") {
    chips.push({
      id: "searchScope",
      kind: "searchScope",
      label: `Scope: ${labelForScope(filter.searchScope)}`,
    });
  }

  if (filter.regex) {
    chips.push({ id: "regex", kind: "regex", label: "Regex" });
  }

  if (filter.caseSensitive) {
    chips.push({
      id: "caseSensitive",
      kind: "caseSensitive",
      label: "Match case",
    });
  }

  if (filter.signature !== "any") {
    chips.push({
      id: "signature",
      kind: "signature",
      label: `Signature: ${labelForSignature(filter.signature)}`,
    });
  }

  for (const author of filter.authors) {
    chips.push({
      id: `author:${author}`,
      kind: "author",
      label: `Author: ${author}`,
      value: author,
    });
  }

  for (const path of filter.paths) {
    chips.push({
      id: `path:${path}`,
      kind: "path",
      label: `Path: ${path}`,
      value: path,
    });
  }

  return chips;
}

/** Concise one-line summary for `HistoryView`'s standing filter chip. */
export function summarizeStandingFilter(
  filter: CommitGraphFilter,
): string | null {
  const parts: string[] = [];
  const text = filter.text.trim();
  if (text) parts.push(`“${text}”`);
  if (filter.selectedBranch) parts.push(filter.selectedBranch);
  for (const chip of activeFacetChips(filter)) {
    parts.push(chip.label);
  }
  if (parts.length === 0) return null;
  return `Commits: ${parts.join(" · ")}`;
}
