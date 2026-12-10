/**
 * In-process code intelligence types matching `src-tauri/src/codeintel/mod.rs`.
 */

// walkIncomplete.ts imports nothing, so this cannot cycle back through here.
import {
  boundText,
  summarizeWalkIncomplete,
  WALK_INCOMPLETE_MAX_CHARS,
} from "./walkIncomplete";
import { isRecord } from "../record";

export interface CodeintelSymbolHit {
  symbol_name: string;
  file_path: string;
  kind: string;
  span_start_line: number;
  span_end_line: number;
  source_span: string;
  /**
   * Set when `source_span` is empty because the file could not be read — a map
   * generation newer than the checkout, or a file since deleted — rather than
   * because the symbol has no body. Without it the two render identically.
   */
  source_unavailable_reason?: string | null;
  /** Source bytes withheld by the query budget; not an unreadable-file error. */
  source_span_omitted_bytes?: number;
  score: number;
}

/** One symbol from `symbols_for_file` — spans only, no source body. */
export interface CodeintelFileSymbol {
  symbol_name: string;
  qualified_name: string;
  kind: string;
  span_start_line: number;
  span_end_line: number;
}

/**
 * Bounded symbols-in-file page. `head_matches` must be true before joining
 * these spans to a working-tree or commit diff.
 */
export interface CodeintelFileSymbols {
  available: boolean;
  reason?: string | null;
  file_path: string;
  requested_head_sha: string;
  generation_id?: number | null;
  generation_head_sha?: string | null;
  head_matches: boolean;
  items: CodeintelFileSymbol[];
  total: number;
  shown: number;
  truncated: boolean;
}

export interface CodeintelEdge {
  source_file: string;
  target_file: string;
  source_symbol: string;
  target_symbol: string;
  confidence: number;
}

export interface CodeintelDeadSymbol {
  symbol_name: string;
  file_path: string;
  confidence: number;
  is_exempt: boolean;
  exemption_reason?: string | null;
}

export interface CodeintelRungHistogram {
  deterministic: number;
  high: number;
  speculative: number;
  filtered_out: number;
}

export interface ScopeReport {
  paths: string[];
  languages: string[];
  kinds?: string[];
  files: number;
  symbols: number;
  corpus_files: number;
  corpus_symbols: number;
  related_tests_outside_scope?: number;
}

/**
 * Whole-tree freshness on a query envelope. `fresh: null` plus a reason means
 * the check did not run — never the same as a verified true/false.
 */
export interface SourceFreshness {
  fresh: boolean | null;
  generation_id?: number;
  reason?: string;
  /** Milliseconds since `status` last walked the tree for this verdict; absent means unknown age, not fresh. */
  verified_age_ms?: number;
}

export interface CodeintelResponse<T> {
  /** Always an object: never infer freshness from an empty result. */
  source_freshness: SourceFreshness;
  available: boolean;
  reason?: string | null;
  items: T[];
  total: number;
  shown: number;
  truncated: boolean;
  /** Producer stopped early — distinct from budget truncation. Omitted when absent. */
  walk_incomplete?: string;
  /** What the uncommitted-worktree overlay contributed or could not (fallback-scan symbols, an unreadable overlay, a failed or capped live change list). Present means the answer is not a plain index read; it is not an early stop. Omitted when absent. */
  overlay_note?: string;
  /** Population across the resolution ladder before any min_rung filter. Omitted when absent. */
  rungs?: CodeintelRungHistogram;
  /** The path, language and kind filters the answer was restricted to, with the scoped and whole corpus sizes. */
  scope?: ScopeReport;
}

export interface CoverageGapPathEntry {
  path: string;
  reason: string;
}

export interface OverLimitGapEntry {
  path: string;
  reason: string;
  bytes: number | null;
  limit: number | null;
}

export interface CoverageGapCategorySummary<T = CoverageGapPathEntry> {
  total: number;
  shown: number;
  truncated: boolean;
  items: T[];
}

export interface CoverageGapSummary {
  budget_refused: CoverageGapCategorySummary<CoverageGapPathEntry>;
  parse_failed: CoverageGapCategorySummary<CoverageGapPathEntry>;
  partial_parse: CoverageGapCategorySummary<CoverageGapPathEntry>;
  over_limit: CoverageGapCategorySummary<OverLimitGapEntry>;
  excluded_by_policy: CoverageGapCategorySummary<CoverageGapPathEntry>;
  discovery_refused: CoverageGapCategorySummary<CoverageGapPathEntry>;
  resolution_budget: CoverageGapCategorySummary<CoverageGapPathEntry>;
  manifest_refused: CoverageGapCategorySummary<CoverageGapPathEntry>;
  read_failed: CoverageGapCategorySummary<CoverageGapPathEntry>;
  quarantined: CoverageGapCategorySummary<CoverageGapPathEntry>;
}

export interface UnresolvedTaxonomy {
  builtin: number;
  host_global: number;
  local_binding: number;
  external: number;
  uninferred_receiver: number;
  unresolved_member: number;
  no_namesake: number;
  module_path: number;
  unresolved: number;
}

export interface LanguageResolution {
  extracts_calls: boolean;
  blind_to?: string[];
  resolved_sites: number;
  unresolved_sites: number;
  explained_sites: number;
  taxonomy: UnresolvedTaxonomy;
  gross_permille: number | null;
  net_permille: number | null;
}

export interface ResolutionRate {
  resolved_sites: number;
  unresolved_sites: number;
  explained_sites: number;
  gross_permille: number | null;
  net_permille: number | null;
  by_language: Record<string, LanguageResolution>;
  vendored_sites: number;
  vendored_files: number;
  call_blind_sites: number;
  measured_resolved_sites: number;
  measured_unresolved_sites: number;
  measured_explained_sites: number;
  taxonomy: UnresolvedTaxonomy;
}

export interface CodeintelStatus {
  available: boolean;
  /** A stale generation can remain available for navigation. */
  is_fresh?: boolean | null;
  freshness_reason?: string | null;
  /** Independent evidence; null or absent means unverified. */
  source_freshness?: boolean | null;
  analyzer_freshness?: boolean | null;
  pending_count?: number | null;
  db_path: string;
  generation_id?: number | null;
  total_files?: number | null;
  total_symbols?: number | null;
  total_edges?: number | null;
  quarantined_count?: number | null;
  coverage_gaps?: CoverageGapSummary | null;
  resolution_rate?: ResolutionRate | null;
  reason?: string | null;
}

function optionalBoolean(value: unknown): boolean | null | undefined {
  if (value === undefined) return undefined;
  if (value === null) return null;
  if (typeof value === "boolean") return value;
  throw new Error("Code map: expected a boolean");
}

function optionalFiniteNumber(value: unknown): number | null | undefined {
  if (value === undefined) return undefined;
  if (value === null) return null;
  if (typeof value === "number" && Number.isFinite(value)) return value;
  throw new Error("Code map: expected a number");
}

function optionalString(value: unknown): string | null | undefined {
  if (value === undefined) return undefined;
  if (value === null) return null;
  if (typeof value === "string") return value;
  throw new Error("Code map: expected a string");
}

function requiredStringList(value: unknown, command: string, field: string): string[] {
  if (!Array.isArray(value) || value.some((entry) => typeof entry !== "string")) {
    throw new Error(`${command} returned no ${field} list`);
  }
  return value;
}

export function unverifiedSourceFreshness(
  reason = "this query did not verify whole-tree freshness",
): SourceFreshness {
  return { fresh: null, reason };
}

/**
 * A boolean here used to mean "verified fresh/stale". The wire is now an
 * object whose `fresh: null` is "unverified" — coercing a leftover boolean
 * would make an unverified envelope look like a completed check.
 */
export function parseSourceFreshness(value: unknown, command = "codeintel"): SourceFreshness {
  if (!isRecord(value)) {
    throw new Error(`${command} source_freshness must be an object`);
  }
  if (value.fresh !== null && typeof value.fresh !== "boolean") {
    throw new Error(`${command} returned a corrupt source_freshness`);
  }
  const generation = value.generation_id;
  if (generation !== undefined && (typeof generation !== "number" || !Number.isFinite(generation))) {
    throw new Error(`${command} returned a corrupt source_freshness`);
  }
  const reason = value.reason;
  if (reason !== undefined && typeof reason !== "string") {
    throw new Error(`${command} returned a corrupt source_freshness`);
  }
  // Rust omits the field when the age is unknown (`skip_serializing_if`), so
  // only "absent" means unknown; any value present must be a whole,
  // non-negative millisecond count (`Option<u64>`).
  const age = value.verified_age_ms;
  if (age !== undefined && (typeof age !== "number" || !Number.isSafeInteger(age) || age < 0)) {
    throw new Error(`${command} returned a corrupt source_freshness`);
  }
  return {
    fresh: value.fresh,
    ...(typeof generation === "number" ? { generation_id: generation } : {}),
    ...(typeof reason === "string" ? { reason } : {}),
    ...(typeof age === "number" ? { verified_age_ms: age } : {}),
  };
}

/**
 * Fold an engine qualification once, at the boundary it arrives through.
 *
 * `walk_incomplete` is unbounded prose written by the devmap kernel: a ~60-word
 * essay per walk, and N per-seed walks concatenate. Folding it here rather than
 * at each render site means a surface cannot forget — the failure mode was
 * exactly that, with four panels reading the same field and three of them
 * printing it verbatim into the UI.
 *
 * Folding is idempotent by design (see summarizeWalkIncomplete), so the callers
 * that already fold keep working unchanged.
 *
 * The one rule: a non-empty qualification may never fold into silence. If the
 * folder finds no clause it can use — prose with no letters or digits at all —
 * the bounded original is kept, because "this answer is qualified" must survive
 * even when "why" cannot be parsed. Only genuinely empty input yields nothing,
 * which is the absence of a qualification rather than the loss of one.
 */
function foldWalkIncomplete(raw: string): string | undefined {
  const folded = summarizeWalkIncomplete([raw]);
  if (folded) return folded;
  const trimmed = raw.trim();
  return trimmed ? boundText(trimmed, WALK_INCOMPLETE_MAX_CHARS) : undefined;
}

/** Clip an engine reason to the same budget a folded qualification gets. */
function boundReason(reason: string | null | undefined): string | null {
  if (reason == null) return null;
  return boundText(reason, WALK_INCOMPLETE_MAX_CHARS);
}

/**
 * Same clip, but `undefined` must survive as `undefined`.
 *
 * `freshness_reason` distinguishes "the backend said nothing" from "the
 * backend said null", and collapsing the two would make an unasked question
 * look like an answered one.
 */
function boundStatusReason(reason: string | null | undefined): string | null | undefined {
  if (reason === undefined) return undefined;
  if (reason === null) return null;
  return boundText(reason, WALK_INCOMPLETE_MAX_CHARS);
}

/**
 * Unwraps a `CodeintelResponse`. Null, a non-object, or an `available: true`
 * payload without `items` is a failed read — Health used to dereference
 * `.available` / `.length` off that and crash the pane, which tore its
 * effects down so a reactive loop looked like a clean stress run.
 */
export function parseCodeintelResponse<T>(
  value: unknown,
  command = "codeintel",
): CodeintelResponse<T> {
  if (!isRecord(value)) {
    throw new Error(`${command} returned no payload`);
  }
  if (typeof value.available !== "boolean") {
    throw new Error(`${command} omitted available`);
  }
  if (value.available) {
    if (!Array.isArray(value.items)) {
      throw new Error(`${command} claimed availability without items`);
    }
    if (typeof value.truncated !== "boolean") {
      throw new Error(`${command} omitted truncated`);
    }
  } else if (value.items !== undefined && !Array.isArray(value.items)) {
    throw new Error(`${command} returned a corrupt items list`);
  }
  const items = Array.isArray(value.items) ? (value.items as T[]) : [];
  const total =
    typeof value.total === "number" && Number.isFinite(value.total)
      ? Math.max(0, Math.trunc(value.total))
      : items.length;
  const shown =
    typeof value.shown === "number" && Number.isFinite(value.shown)
      ? Math.max(0, Math.trunc(value.shown))
      : items.length;
  const rungs = value.rungs;
  let histogram: CodeintelRungHistogram | undefined;
  if (rungs !== undefined && rungs !== null) {
    if (!isRecord(rungs)) {
      throw new Error(`${command} returned a corrupt confidence breakdown`);
    }
    const num = (key: keyof CodeintelRungHistogram) => {
      const raw = rungs[key];
      if (typeof raw !== "number" || !Number.isFinite(raw)) {
        throw new Error(`${command} returned a corrupt confidence breakdown`);
      }
      return raw;
    };
    histogram = {
      deterministic: num("deterministic"),
      high: num("high"),
      speculative: num("speculative"),
      filtered_out: num("filtered_out"),
    };
  }
  const scope = parseScopeReport(value.scope, command);
  const walk = value.walk_incomplete;
  if (walk !== undefined && typeof walk !== "string") {
    throw new Error(`${command} returned a corrupt walk_incomplete`);
  }
  const foldedWalk = typeof walk === "string" ? foldWalkIncomplete(walk) : undefined;
  return {
    source_freshness: parseSourceFreshness(value.source_freshness, command),
    available: value.available,
    // Bounded, not folded. `reason` is engine prose like `walk_incomplete` and
    // is just as unbounded, but it is frequently a short exact phrase that
    // callers compare and display verbatim, so clipping keeps it intact up to
    // the budget while refusing to hand a panel an essay. The ellipsis
    // `boundText` appends is what says the tail exists.
    reason: boundReason(optionalString(value.reason)),
    items,
    total,
    shown,
    truncated: value.truncated === true,
    ...(foldedWalk !== undefined ? { walk_incomplete: foldedWalk } : {}),
    ...(histogram ? { rungs: histogram } : {}),
    ...(scope ? { scope } : {}),
  };
}

/** Validates the optional `scope` field field by field; absent or null stays absent. */
function parseScopeReport(raw: unknown, command: string): ScopeReport | undefined {
  if (raw === undefined || raw === null) return undefined;
  const corrupt = () => new Error(`${command} returned a corrupt scope`);
  if (!isRecord(raw)) throw corrupt();
  const strings = (field: unknown): string[] => {
    if (!Array.isArray(field) || !field.every((entry) => typeof entry === "string")) {
      throw corrupt();
    }
    return field as string[];
  };
  const count = (field: unknown): number => {
    if (typeof field !== "number" || !Number.isFinite(field)) throw corrupt();
    return field;
  };
  return {
    paths: strings(raw.paths),
    languages: strings(raw.languages),
    ...(raw.kinds !== undefined ? { kinds: strings(raw.kinds) } : {}),
    files: count(raw.files),
    symbols: count(raw.symbols),
    corpus_files: count(raw.corpus_files),
    corpus_symbols: count(raw.corpus_symbols),
    ...(raw.related_tests_outside_scope !== undefined
      ? { related_tests_outside_scope: count(raw.related_tests_outside_scope) }
      : {}),
  };
}

/** Unwraps `cmd_codeintel_symbols_for_file`. */
export function parseCodeintelFileSymbols(
  value: unknown,
  command = "cmd_codeintel_symbols_for_file",
): CodeintelFileSymbols {
  if (!isRecord(value)) {
    throw new Error(`${command} returned no payload`);
  }
  if (typeof value.available !== "boolean") {
    throw new Error(`${command} omitted available`);
  }
  if (typeof value.head_matches !== "boolean") {
    throw new Error(`${command} omitted head_matches`);
  }
  if (typeof value.file_path !== "string" || typeof value.requested_head_sha !== "string") {
    throw new Error(`${command} omitted file_path or requested_head_sha`);
  }
  if (!Array.isArray(value.items)) {
    throw new Error(`${command} omitted items`);
  }
  const items: CodeintelFileSymbol[] = value.items.map((raw, index) => {
    if (!isRecord(raw)) throw new Error(`${command} items[${index}] is not an object`);
    for (const key of ["symbol_name", "qualified_name", "kind"] as const) {
      if (typeof raw[key] !== "string") {
        throw new Error(`${command} items[${index}] omitted ${key}`);
      }
    }
    for (const key of ["span_start_line", "span_end_line"] as const) {
      if (typeof raw[key] !== "number" || !Number.isFinite(raw[key])) {
        throw new Error(`${command} items[${index}] omitted ${key}`);
      }
    }
    return {
      symbol_name: raw.symbol_name as string,
      qualified_name: raw.qualified_name as string,
      kind: raw.kind as string,
      span_start_line: raw.span_start_line as number,
      span_end_line: raw.span_end_line as number,
    };
  });
  const total =
    typeof value.total === "number" && Number.isFinite(value.total)
      ? Math.max(0, Math.trunc(value.total))
      : items.length;
  const shown =
    typeof value.shown === "number" && Number.isFinite(value.shown)
      ? Math.max(0, Math.trunc(value.shown))
      : items.length;
  return {
    available: value.available,
    reason: optionalString(value.reason) ?? null,
    file_path: value.file_path,
    requested_head_sha: value.requested_head_sha,
    generation_id: optionalFiniteNumber(value.generation_id) ?? null,
    generation_head_sha: optionalString(value.generation_head_sha) ?? null,
    head_matches: value.head_matches,
    items,
    total,
    shown,
    truncated: value.truncated === true,
  };
}

function requiredFiniteNumber(value: unknown, command: string, field: string): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    throw new Error(`${command} returned a corrupt ${field}`);
  }
  return value;
}

function nullableFiniteNumber(value: unknown, command: string, field: string): number | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "number" && Number.isFinite(value)) return value;
  throw new Error(`${command} returned a corrupt ${field}`);
}

function parseCoverageGapPathEntry(
  value: unknown,
  command: string,
  category: string,
): CoverageGapPathEntry {
  if (!isRecord(value) || typeof value.path !== "string" || typeof value.reason !== "string") {
    throw new Error(`${command} returned a corrupt coverage_gaps.${category} item`);
  }
  return { path: value.path, reason: value.reason };
}

function parseOverLimitGapEntry(value: unknown, command: string): OverLimitGapEntry {
  if (!isRecord(value) || typeof value.path !== "string" || typeof value.reason !== "string") {
    throw new Error(`${command} returned a corrupt coverage_gaps.over_limit item`);
  }
  return {
    path: value.path,
    reason: value.reason,
    bytes: nullableFiniteNumber(value.bytes, command, "coverage_gaps.over_limit.bytes"),
    limit: nullableFiniteNumber(value.limit, command, "coverage_gaps.over_limit.limit"),
  };
}

function parseCoverageGapCategory<T>(
  value: unknown,
  command: string,
  category: string,
  parseItem: (item: unknown) => T,
): CoverageGapCategorySummary<T> {
  if (!isRecord(value)) {
    throw new Error(`${command} returned a corrupt coverage_gaps.${category}`);
  }
  const total = requiredFiniteNumber(value.total, command, `coverage_gaps.${category}.total`);
  const shown = requiredFiniteNumber(value.shown, command, `coverage_gaps.${category}.shown`);
  if (typeof value.truncated !== "boolean") {
    throw new Error(`${command} returned a corrupt coverage_gaps.${category}.truncated`);
  }
  if (!Array.isArray(value.items)) {
    throw new Error(`${command} returned a corrupt coverage_gaps.${category}.items`);
  }
  return {
    total,
    shown,
    truncated: value.truncated,
    items: value.items.map(parseItem),
  };
}

function optionalCoverageGapSummary(
  value: unknown,
  command: string,
): CoverageGapSummary | null | undefined {
  if (value === undefined) return undefined;
  if (value === null) return null;
  if (!isRecord(value)) {
    throw new Error(`${command} returned a corrupt coverage_gaps`);
  }
  const pathCategory = (key: string) =>
    parseCoverageGapCategory(value[key], command, key, (item) =>
      parseCoverageGapPathEntry(item, command, key),
    );
  return {
    budget_refused: pathCategory("budget_refused"),
    parse_failed: pathCategory("parse_failed"),
    partial_parse: pathCategory("partial_parse"),
    over_limit: parseCoverageGapCategory(value.over_limit, command, "over_limit", (item) =>
      parseOverLimitGapEntry(item, command),
    ),
    excluded_by_policy: pathCategory("excluded_by_policy"),
    discovery_refused: pathCategory("discovery_refused"),
    resolution_budget: pathCategory("resolution_budget"),
    manifest_refused: pathCategory("manifest_refused"),
    read_failed: pathCategory("read_failed"),
    quarantined: pathCategory("quarantined"),
  };
}

function defaultTaxonomy(): UnresolvedTaxonomy {
  return {
    builtin: 0,
    host_global: 0,
    local_binding: 0,
    external: 0,
    uninferred_receiver: 0,
    unresolved_member: 0,
    no_namesake: 0,
    module_path: 0,
    unresolved: 0,
  };
}

function parseUnresolvedTaxonomy(
  value: unknown,
  command: string,
  field: string,
): UnresolvedTaxonomy {
  if (value === undefined || value === null) {
    return defaultTaxonomy();
  }
  if (!isRecord(value)) {
    throw new Error(`${command} returned a corrupt ${field}`);
  }
  return {
    builtin: requiredFiniteNumber(value.builtin, command, `${field}.builtin`),
    host_global: requiredFiniteNumber(value.host_global, command, `${field}.host_global`),
    local_binding: requiredFiniteNumber(value.local_binding, command, `${field}.local_binding`),
    external: requiredFiniteNumber(value.external, command, `${field}.external`),
    uninferred_receiver: requiredFiniteNumber(
      value.uninferred_receiver,
      command,
      `${field}.uninferred_receiver`,
    ),
    unresolved_member: requiredFiniteNumber(
      value.unresolved_member,
      command,
      `${field}.unresolved_member`,
    ),
    no_namesake: requiredFiniteNumber(value.no_namesake, command, `${field}.no_namesake`),
    module_path: requiredFiniteNumber(value.module_path, command, `${field}.module_path`),
    unresolved: requiredFiniteNumber(value.unresolved, command, `${field}.unresolved`),
  };
}

function parseLanguageResolution(
  value: unknown,
  command: string,
  language: string,
): LanguageResolution {
  if (!isRecord(value)) {
    throw new Error(`${command} returned a corrupt resolution_rate.by_language.${language}`);
  }
  const extracts_calls =
    value.extracts_calls === undefined
      ? false
      : typeof value.extracts_calls === "boolean"
        ? value.extracts_calls
        : (() => {
            throw new Error(
              `${command} returned a corrupt resolution_rate.by_language.${language}.extracts_calls`,
            );
          })();
  const blind_to =
    value.blind_to === undefined
      ? undefined
      : requiredStringList(value.blind_to, command, `resolution_rate.by_language.${language}.blind_to`);
  return {
    extracts_calls,
    ...(blind_to !== undefined ? { blind_to } : {}),
    resolved_sites: requiredFiniteNumber(
      value.resolved_sites,
      command,
      `resolution_rate.by_language.${language}.resolved_sites`,
    ),
    unresolved_sites: requiredFiniteNumber(
      value.unresolved_sites,
      command,
      `resolution_rate.by_language.${language}.unresolved_sites`,
    ),
    explained_sites: requiredFiniteNumber(
      value.explained_sites,
      command,
      `resolution_rate.by_language.${language}.explained_sites`,
    ),
    taxonomy: parseUnresolvedTaxonomy(
      value.taxonomy,
      command,
      `resolution_rate.by_language.${language}.taxonomy`,
    ),
    gross_permille: nullableFiniteNumber(
      value.gross_permille,
      command,
      `resolution_rate.by_language.${language}.gross_permille`,
    ),
    net_permille: nullableFiniteNumber(
      value.net_permille,
      command,
      `resolution_rate.by_language.${language}.net_permille`,
    ),
  };
}

function optionalResolutionRate(
  value: unknown,
  command: string,
): ResolutionRate | null | undefined {
  if (value === undefined) return undefined;
  if (value === null) return null;
  if (!isRecord(value)) {
    throw new Error(`${command} returned a corrupt resolution_rate`);
  }
  if (!isRecord(value.by_language)) {
    throw new Error(`${command} returned a corrupt resolution_rate.by_language`);
  }
  const by_language: Record<string, LanguageResolution> = {};
  for (const [language, entry] of Object.entries(value.by_language)) {
    by_language[language] = parseLanguageResolution(entry, command, language);
  }
  const defaultZero = (field: string): number => {
    const raw = value[field];
    if (raw === undefined || raw === null) return 0;
    return requiredFiniteNumber(raw, command, `resolution_rate.${field}`);
  };
  return {
    resolved_sites: requiredFiniteNumber(
      value.resolved_sites,
      command,
      "resolution_rate.resolved_sites",
    ),
    unresolved_sites: requiredFiniteNumber(
      value.unresolved_sites,
      command,
      "resolution_rate.unresolved_sites",
    ),
    explained_sites: requiredFiniteNumber(
      value.explained_sites,
      command,
      "resolution_rate.explained_sites",
    ),
    gross_permille: nullableFiniteNumber(
      value.gross_permille,
      command,
      "resolution_rate.gross_permille",
    ),
    net_permille: nullableFiniteNumber(value.net_permille, command, "resolution_rate.net_permille"),
    by_language,
    vendored_sites: defaultZero("vendored_sites"),
    vendored_files: defaultZero("vendored_files"),
    call_blind_sites: defaultZero("call_blind_sites"),
    measured_resolved_sites: defaultZero("measured_resolved_sites"),
    measured_unresolved_sites: defaultZero("measured_unresolved_sites"),
    measured_explained_sites: defaultZero("measured_explained_sites"),
    taxonomy: parseUnresolvedTaxonomy(value.taxonomy, command, "resolution_rate.taxonomy"),
  };
}

/**
 * Unwraps `cmd_codeintel_status`. A null IPC result used to become
 * `graph.value.available` in Health and crash the pane mid-scan.
 */
export function parseCodeintelStatus(
  value: unknown,
  command = "cmd_codeintel_status",
): CodeintelStatus {
  if (!isRecord(value)) {
    throw new Error(`${command} returned no payload`);
  }
  if (typeof value.available !== "boolean") {
    throw new Error(`${command} omitted available`);
  }
  if (value.available && typeof value.db_path !== "string") {
    throw new Error(`${command} claimed availability without db_path`);
  }
  return {
    available: value.available,
    is_fresh: optionalBoolean(value.is_fresh),
    // Prose, and long in practice — the analyzer-freshness reason runs to a
    // couple of hundred characters explaining which grammar could not be
    // checked. Bounded here for the same reason `reason` is, so no panel has
    // to remember.
    freshness_reason: boundStatusReason(optionalString(value.freshness_reason)),
    source_freshness: optionalBoolean(value.source_freshness),
    analyzer_freshness: optionalBoolean(value.analyzer_freshness),
    pending_count: optionalFiniteNumber(value.pending_count),
    db_path: typeof value.db_path === "string" ? value.db_path : "",
    generation_id: optionalFiniteNumber(value.generation_id),
    total_files: optionalFiniteNumber(value.total_files),
    total_symbols: optionalFiniteNumber(value.total_symbols),
    total_edges: optionalFiniteNumber(value.total_edges),
    quarantined_count: optionalFiniteNumber(value.quarantined_count),
    coverage_gaps: optionalCoverageGapSummary(value.coverage_gaps, command),
    resolution_rate: optionalResolutionRate(value.resolution_rate, command),
    reason: boundReason(optionalString(value.reason)),
  };
}

export type CodeintelRung = "deterministic" | "high" | "speculative";

export interface CodeintelNeighbors {
  target: string;
  callers: CodeintelResponse<CodeintelEdge>;
  callees: CodeintelResponse<CodeintelEdge>;
}

export interface CodeintelBlastLayer {
  depth: number;
  nodes: string[];
  node_count: number;
  nodes_omitted: number;
  lowest_confidence?: number | null;
}

export interface CodeintelBlastRadius {
  seeds: string[];
  unmatched_targets: string[];
  layers: CodeintelResponse<CodeintelBlastLayer>;
  total_impacted: number;
}

export interface CodeintelLayeredImpact {
  available: boolean;
  reason?: string | null;
  edges: CodeintelResponse<CodeintelEdge>;
  blast_radius: CodeintelBlastRadius;
}

export type DevmapLookup = "explicit_env" | "saved_config" | "path_search" | "test_override";

export interface DevmapBuildOutcome {
  ok: boolean;
  binary: string;
  lookup: DevmapLookup;
  exit_code?: number | null;
  stdout: string;
  stderr: string;
  timed_out: boolean;
  report?: unknown;
}

/**
 * Why a failed devmap build failed, in the CLI's own words.
 *
 * Under `--json` the CLI answers a refusal as one `{"error": ...}` document on
 * stdout and keeps its human lines off stderr, so stderr is empty for exactly
 * the failures that have a reason. The envelope comes first, then stderr, then
 * the caller's fallback. This helper never quotes stdout: it is a JSON document,
 * not a sentence.
 */
export function buildFailureReason(outcome: DevmapBuildOutcome, fallback: string): string {
  const report: unknown = outcome.report;
  if (report && typeof report === "object") {
    const error = (report as { error?: unknown }).error;
    if (typeof error === "string" && error.trim() !== "") return error.trim();
  }
  return outcome.stderr.trim() || fallback;
}

export interface DevmapCliStatus {
  available: boolean;
  binary?: string | null;
  lookup?: DevmapLookup | null;
  reason?: string | null;
  status?: DevmapStatusPayload | null;
  /**
   * Set when the backend's spawn gate declined to start the probe under load:
   * nothing was examined, so the status is unknown, not unavailable. Typed so
   * the panel never infers "tool missing" from `available: false` alone.
   */
  deferral?: CliDeferral | null;
}

/** What a deferred `devmap status` still knows (`Deferral` in devmap/cli.rs). */
export interface CliDeferral {
  /** The last good reading this app took of the repository, or null for none. */
  last_good: LastGoodIndex | null;
}

/** The last good `devmap status` reading and its age (`LastGoodIndex` in devmap/cli.rs). */
export interface LastGoodIndex {
  generation_id: number | null;
  /** Milliseconds between that reading and the deferred answer. */
  age_ms: number;
  /**
   * Whether the index matches the tree now: true, false or null (not known),
   * the three readings of DevMap's own `source_freshness`. The backend never
   * sends true here, because nothing was re-examined.
   */
  fresh: boolean | null;
  fresh_reason: string;
}

/** Fields the Map freshness strip reads from `devmap status --json`. */
export interface DevmapStatusPayload {
  is_fresh?: boolean;
  schema_outdated?: boolean;
  schema_version?: number;
  expected_schema_version?: number;
  generation_id?: number;
  node_count?: number;
  edge_count?: number;
  pending_count?: number;
  degraded_reason?: string | null;
  coverage_gaps?: Record<string, unknown> | null;
  [key: string]: unknown;
}

export interface RepoMapCapMeta {
  shown: number;
  total: number;
  truncated: boolean;
}

export interface RepoMapUnwiredMeta extends RepoMapCapMeta {
  excluded_coverage_loss: number;
  excluded_import_blind: number;
  /**
   * Files that were never liveness candidates: prose, data, configuration,
   * lockfiles, environment files.
   *
   * Optional because a map written by a kernel older than the file-liveness
   * rule carries neither this key nor the two below, and an older map must
   * keep loading. `undefined` means "this producer did not say", which is a
   * different fact from `0` and is what the panel renders.
   */
  excluded_not_code?: number;
  /** How many of each, keyed by the reason the kernel recorded. */
  excluded_not_code_reasons?: Record<string, number>;
  /** Code reached by something no import edge records. */
  excluded_exempt?: number;
  /**
   * The subset of `excluded_exempt` whose language puts the unit of use at the
   * directory — a Terraform `.tf` file. A sub-count, never a peer: adding it to
   * `excluded_exempt` double-counts.
   */
  excluded_directory_unit?: number;
}

export interface RepoMapDeadSymbolMeta extends RepoMapCapMeta {
  count: number;
  by_confidence?: {
    shown?: { extracted?: number; inferred?: number; ambiguous?: number };
    total?: { extracted?: number; inferred?: number; ambiguous?: number };
  };
}

export interface RepoMapSubsystemsMeta extends RepoMapCapMeta {
  dropped_no_area: number;
  neighbors_shown: number;
  neighbors_total: number;
  neighbors_truncated: boolean;
  handoff_paths_shown: number;
  handoff_paths_total: number;
  handoff_paths_truncated: boolean;
  role_files_shown: number;
  role_files_total: number;
  role_files_truncated: boolean;
  neighbors_endpoints_unresolved: number;
}

export interface RepoMapLivenessMeta {
  engine?: string | null;
  dead_symbol: RepoMapDeadSymbolMeta;
  entry_roots: RepoMapCapMeta;
  subsystems: RepoMapSubsystemsMeta;
  important_files: RepoMapCapMeta;
  unwired: RepoMapUnwiredMeta;
  unavailable: Record<string, string>;
}

export interface RepoMapSubsystem {
  area: string;
  summary: string;
  entry_points: string[];
  critical_files: string[];
  neighbors: string[];
  handoff_paths: string[];
  /** Capped samples per role. Always pair with `role_file_counts`. */
  role_files: Record<string, string[]>;
  /** Real per-role totals beside the capped samples. */
  role_file_counts: Record<string, number>;
}

export interface RepoMapDocument {
  map_engine?: string | null;
  generated_head: string;
  indexed_hash: string;
  content_fingerprint: string;
  graph_degraded: boolean;
  graph_degraded_reason: string;
  /** When true, ignore `unreachable_files` entirely. */
  liveness_unreachable_unreliable: boolean;
  entry_roots: string[];
  subsystems: RepoMapSubsystem[];
  unwired_candidates: string[];
  dead_symbol_candidates: string[];
  unreachable_files: string[];
  liveness_meta: RepoMapLivenessMeta;
  languages: string[];
  important_files: string[];
  package_managers: string[];
  test_commands: string[];
  resolution_rate?: unknown;
  meta?: unknown;
  dead_clusters?: unknown;
  dead_clusters_truncated?: boolean;
  dead_clusters_incomplete?: string | null;
}

/** Mirrors the Rust `RepoMapFailure`: the action a failed map load needs. */
export type RepoMapFailure = "no_sqlite_store" | "map_artifact_failed";

export interface RepoMapLoad {
  available: boolean;
  reason?: string | null;
  path?: string | null;
  map?: RepoMapDocument | null;
  /** Absent when the map loaded, and when the refusal came before any file was looked at. */
  failure?: RepoMapFailure | null;
}

export interface DevmapPreviewFileResult {
  file_path: string;
  available: boolean;
  reason?: string | null;
  report?: DevmapPreviewReport | null;
}

export interface DevmapPreviewCaller {
  source_file?: string;
  source_symbol?: string;
  target_symbol?: string;
  confidence?: number;
  [key: string]: unknown;
}

export interface DevmapPreviewReport {
  file_path: string;
  parse_status: string;
  delta_available: boolean;
  file_is_indexed: boolean;
  compared_against: string;
  degraded_reason?: string | null;
  symbols: unknown[];
  bodies_not_compared: number;
  ambiguous_callers: number;
  broken_callers: CodeintelResponse<DevmapPreviewCaller>;
}

export interface DevmapPreviewOutcome {
  available: boolean;
  binary?: string | null;
  lookup?: DevmapLookup | null;
  reason?: string | null;
  files: DevmapPreviewFileResult[];
  cancelled: boolean;
  /** True when the batch was capped before every file was previewed. */
  truncated?: boolean;
  files_total?: number;
  files_omitted?: number;
}

/** Payload of the `devmap-build-progress` event. */
export interface DevmapBuildProgress {
  repository: string;
  stage: number;
  total_stages: number;
}

/**
 * Unwrap `cmd_devcouncil_init`. A null or non-conforming payload is a failed
 * read, not a repository that happens to be uninitialized: `autoInit` records
 * the throw and retries on the next scope change, where silently accepting
 * `null` would leave the caller reading `undefined.status` and calling that a
 * clean result.
 */
export function parseInitReport(value: unknown, command = "devcouncil"): InitReport {
  if (!isRecord(value)) throw new Error(`${command} returned no payload`);
  const exclude = value.exclude;
  if (!isRecord(exclude) || typeof exclude.status !== "string") {
    throw new Error(`${command} returned no exclude outcome`);
  }
  if (typeof value.repo !== "string" || typeof value.state_dir !== "string") {
    throw new Error(`${command} omitted the repository it acted on`);
  }
  return {
    repo: value.repo,
    state_dir: value.state_dir,
    exclude: exclude as unknown as ExcludeOutcome,
    workspace_registry: optionalString(value.workspace_registry) ?? null,
    workspace_reason: optionalString(value.workspace_reason) ?? null,
    skipped_untrusted: requiredStringList(value.skipped_untrusted, command, "skipped_untrusted"),
    skipped_unavailable: requiredStringList(value.skipped_unavailable, command, "skipped_unavailable"),
    devmap_available: value.devmap_available === true,
  };
}

/**
 * Unwrap `cmd_devcouncil_suite_status`.
 *
 * `warnings` is the field that must never be invented: an absent or malformed
 * list is a probe that did not report, so it becomes an empty list *and* a
 * `doctor_reason`, which `healthSummary` renders as unchecked rather than
 * clean.
 */
export function parseSuiteReport(value: unknown, command = "devcouncil"): SuiteReport {
  if (!isRecord(value)) throw new Error(`${command} returned no payload`);
  const suite = value.suite;
  if (!isRecord(suite) || !Array.isArray(suite.components) || !Array.isArray(suite.presets)) {
    throw new Error(`${command} returned no component inventory`);
  }
  const warnings = Array.isArray(value.warnings)
    ? value.warnings.filter((entry): entry is string => typeof entry === "string")
    : null;
  const reason = optionalString(value.doctor_reason) ?? null;
  return {
    suite: {
      components: suite.components as ComponentStatus[],
      presets: suite.presets as PresetStatus[],
      complete: suite.complete === true,
    },
    doctor: isRecord(value.doctor) ? (value.doctor as unknown as DoctorReport) : null,
    doctor_reason:
      reason ?? (warnings === null ? `${command} returned no warning list` : null),
    warnings: warnings ?? [],
  };
}

/**
 * Unwrap an integration plan. `entries` defaulting to `[]` on a malformed
 * payload would present a write as a no-op, so an absent list is an error —
 * and `available: false` keeps `is_current` from reading as "already set up".
 */
export function parseIntegrationPlan(value: unknown, command = "devmap"): IntegrationPlan {
  if (!isRecord(value)) throw new Error(`${command} returned no payload`);
  if (typeof value.host !== "string") throw new Error(`${command} returned no host`);
  if (value.available === true && !Array.isArray(value.entries)) {
    throw new Error(`${command} claimed availability without an entry list`);
  }
  const count = (raw: unknown) =>
    typeof raw === "number" && Number.isSafeInteger(raw) && raw >= 0 ? raw : 0;
  return {
    available: value.available === true,
    host: value.host,
    repo: optionalString(value.repo) ?? "",
    applied: value.applied === true,
    reason: optionalString(value.reason) ?? null,
    entries: Array.isArray(value.entries) ? (value.entries as IntegrationEntry[]) : [],
    notes: Array.isArray(value.notes)
      ? value.notes.filter((note): note is string => typeof note === "string")
      : [],
    repo_changes: count(value.repo_changes),
    outside_changes: count(value.outside_changes),
    protected: Array.isArray(value.protected)
      ? value.protected.filter((entry): entry is string => typeof entry === "string")
      : [],
  };
}

/* ── DevCouncil component inventory ────────────────────────────────────── */

/** How much GitPulse depends on one DevCouncil component. */
export type ComponentNeed = "required" | "host_resolved" | "optional";

/**
 * How a component's version was established — or why it could not be.
 * Modern DevCouncil components report universal version and component identity
 * via JSON on `--version`. For legacy binaries lacking a version flag,
 * "installed" and "version known" remain separate facts and render differently.
 */
export type VersionReading =
  | { kind: "reported"; version: string }
  | { kind: "not_exposed"; detail: string }
  | { kind: "unavailable"; detail: string };

export interface ComponentStatus {
  id: string;
  label: string;
  need: ComponentNeed;
  purpose: string;
  installed: boolean;
  path: string | null;
  version: VersionReading;
  reason: string | null;
  presets: string[];
}

export interface PresetStatus {
  id: string;
  present: number;
  total: number;
  missing: string[];
}

/** Installation warnings from `devmap doctor`. */
export interface DoctorReport {
  available: boolean;
  binary: string | null;
  reason: string | null;
  binary_skew_warning: string | null;
  duplicate_mcp_registration_warning: string | null;
  stale_server_warning: string | null;
  plugin_warning: string | null;
  missing_binary_warning: string | null;
  stray_state_warning: string | null;
  /**
   * Every other `*_warning` devmap emitted, as `key: text`.
   *
   * The named fields are the ones GitPulse can order by consequence; this is
   * what stops the next one devmap adds from being silently dropped, the way
   * `stray_state_warning` was for as long as the field list was hand-written.
   */
  extra_warnings: string[];
  expected_schema_version: number | null;
  code_graph_schema_version: number | null;
  linked_grammar_count: number | null;
  version: string | null;
}

export interface SuiteStatus {
  components: ComponentStatus[];
  presets: PresetStatus[];
  /** Every required and host-resolved component is present. */
  complete: boolean;
}

export interface SuiteReport {
  suite: SuiteStatus;
  doctor: DoctorReport | null;
  /** Why `doctor` is absent. An absent doctor is never "no warnings". */
  doctor_reason: string | null;
  warnings: string[];
}

export type DevcouncilInstallPreset = "devmap" | "analysis";

/* ── Agent-host integration ────────────────────────────────────────────── */

export type IntegrationHost = "claude" | "cursor" | "codex" | "antigravity";

export type IntegrationKind = "guide" | "project_mcp" | "global_mcp" | "hook" | "skill";

export interface IntegrationEntry {
  kind: IntegrationKind;
  path: string;
  disposition: string;
  note: string | null;
  changed: boolean;
  /** Outside the repository — the user's home directory. */
  outside_repo: boolean;
}

export interface IntegrationPlan {
  available: boolean;
  host: string;
  repo: string;
  applied: boolean;
  reason: string | null;
  entries: IntegrationEntry[];
  notes: string[];
  repo_changes: number;
  outside_changes: number;
  /** Guides an existing hand-written file owns; applying leaves them alone. */
  protected: string[];
}

/** Ignore hygiene for one repository's DevMap state directory. */
export type ExcludeOutcome =
  | { status: "already_ignored"; source: string }
  | { status: "added"; file: string; pattern: string }
  | { status: "not_needed"; reason: string }
  | { status: "refused"; reason: string };

/** What `cmd_devcouncil_init` did, or declined to do, for one repository. */
export interface InitReport {
  repo: string;
  state_dir: string;
  exclude: ExcludeOutcome;
  workspace_registry: string | null;
  workspace_reason: string | null;
  /**
   * Open tabs left out of a written registry because trust refused them.
   * Empty when none were skipped. A refused host is `workspace_reason`
   * with `workspace_registry` null, not an entry here.
   */
  skipped_untrusted: string[];
  /**
   * Open tabs left out of a written registry because they could not be
   * registered at all — gone from disk, no longer a repository — each as
   * `path: reason`. One such tab used to fail the whole sync.
   */
  skipped_unavailable: string[];
  devmap_available: boolean;
}

/** Decision from the live-index gate (`decide_live_refresh`). */
export type LiveRefreshDecision =
  | "refresh"
  | "skip_fresh"
  | "skip_building"
  | "skip_schema_outdated"
  | "skip_unavailable"
  | "skip_cooldown"
  | "skip_daemon"
  /**
   * The backend's spawn gate declined to start the probe or build under load.
   * Nothing was examined; ask again after a backoff, never settle on it.
   */
  | "skip_deferred"
  /**
   * The person turned off live index refresh in Settings → Features and this
   * was a watcher tick. Nothing was examined or built; settle it as a skip.
   */
  | "skip_disabled"
  /**
   * A build was started on a background thread and the call did not wait for
   * it. The next ask for the repository collects its outcome (a `refresh`
   * carrying the build); until then every ask answers `skip_building`.
   */
  | "started";

export interface LiveRefreshFactsDto {
  available: boolean;
  is_fresh: boolean;
  schema_ok: boolean;
  already_building: boolean;
  /** A full `devmap build` can repair this store (the CLI's own judgement). */
  rebuild_required?: boolean;
  /** `repo_map.json` / `code_graph.json` absent from the resolved state dir. */
  artifacts_missing?: boolean;
  /**
   * Paths a `devmap serve` daemon has queued and not yet folded in. `null` is
   * "no daemon answered, or we did not ask" — never "a daemon with nothing to
   * do", which is `0`, and which does *not* excuse a stale store.
   */
  daemon_pending?: number | null;
}

export interface LiveRefreshOutcome {
  decision: LiveRefreshDecision;
  facts: LiveRefreshFactsDto;
  build?: DevmapBuildOutcome | null;
  reason?: string | null;
  /**
   * How long the backend now waits before the next automatic build: the
   * remaining wait when `decision` is `skip_cooldown`, and the rest a finished
   * build just set when it is `refresh`. A watcher tick inside it is answered
   * without a build, so the next ask is held until it ends.
   */
  cooldown_remaining_ms?: number | null;
  /**
   * The last automatic build ran past its deadline and automatic indexing is
   * paused (at least 10 min). Set on that build's outcome and on every
   * `skip_cooldown` answered during the pause.
   */
  index_too_slow?: boolean;
  /**
   * The build wrote consumer artifacts that were missing beforehand. Such a
   * build reports the *store* `unchanged` whenever the database was already
   * current, so this is the only signal that a new map was published.
   */
  artifacts_restored?: boolean;
}

/** Envelope from `cmd_devmap_viz` / `cmd_devmap_map_preview` / docs graph. */
export type GraphVizKind = "code_graph" | "map_preview";
/** Client-built doc navigator graph — not a Rust `GraphVizKind` variant. */
export type DocGraphKind = "doc_graph";
export type CanvasGraphKind = GraphVizKind | DocGraphKind;

export interface GraphVizNodeFlag {
  flag: string;
  confidence?: string;
}

export interface GraphVizNode {
  id: string;
  name: string;
  /** DevMap classification; for subsystems, every attributed file is documentation. */
  documentation?: boolean;
  kind?: string;
  path?: string;
  area?: string;
  community?: string;
  language?: string;
  lang?: string;
  line?: number;
  degree?: number;
  flags?: GraphVizNodeFlag[];
  /** Map-preview sizing hint. */
  val?: number;
  file_count?: number;
  summary?: string;
  entry?: boolean;
  /** Optional layout coordinates when the payload supplies them. */
  x?: number;
  y?: number;
}

export interface GraphVizLink {
  source: string;
  target: string;
  kind?: string;
  confidence?: number | null;
  /** Number of distinct source relationships aggregated into this link. */
  evidence_count?: number;
  resolution?: string;
  label?: string;
}

export interface GraphVizCounts {
  nodes_shown: number;
  nodes_total: number;
  nodes_truncated: boolean;
  links_shown?: number;
  links_total?: number;
  max_nodes?: number;
}

export interface GraphVizPayload {
  level?: string;
  nodes: GraphVizNode[];
  links: GraphVizLink[];
  counts?: GraphVizCounts;
  communities?: Record<string, number>;
  generation_id?: number | string | null;
  subsystems?: unknown[];
  unresolved_handoffs?: unknown[];
  liveness?: unknown;
  meta?: {
    coverage?: { indexed_total?: number; in_subsystems?: number };
    [key: string]: unknown;
  };
}

export interface GraphVizLoad {
  available: boolean;
  reason?: string | null;
  path?: string | null;
  /** Rust sends GraphVizKind; the doc navigator may set DocGraphKind locally. */
  kind: CanvasGraphKind;
  payload?: GraphVizPayload | null;
}

/* ── Multi-repo workspace registry (devmap workspace.json) ─────────────── */

export interface WorkspaceRepoEntry {
  name: string;
  root: string;
  db: string;
  db_path: string;
}

export interface WorkspaceSnapshot {
  version: number;
  registry_root: string;
  registry_path: string;
  repos: WorkspaceRepoEntry[];
  /** Open-tab paths this sync skipped because trust refused them. Empty on list. */
  skipped_untrusted: string[];
  /** Open-tab paths this sync could not register, as `path: reason`. Empty on list. */
  skipped_unavailable: string[];
}

export interface WorkspaceRepoUnavailable {
  repo: string;
  reason: string;
}

export interface WorkspaceFederatedHit {
  repo: string;
  symbol_name: string;
  file_path: string;
  kind: string;
  span_start_line: number;
  span_end_line: number;
  source_span: string;
  source_unavailable_reason?: string | null;
  score: number;
}

export interface WorkspaceSearchResult {
  items: WorkspaceFederatedHit[];
  repos_queried: number;
  unavailable: WorkspaceRepoUnavailable[];
  total: number;
  shown: number;
  hidden: number;
  truncated: boolean;
  /** True when TF-IDF name ranking was requested — not AI search. */
  semantic: boolean;
}

export interface WorkspaceLinkCandidate {
  from_repo: string;
  from_file: string;
  module_specifier: string;
  to_repo: string;
  evidence: string;
}

export interface WorkspaceLinksResult {
  links: WorkspaceLinkCandidate[];
  /** What could not be read, per repository and why. Empty `links` means "none" only when this is empty too. */
  coverage_gaps: { repo: string; reason: string }[];
  count: number;
  repos_considered: number;
}

/** One cone symbol a suspect commit touched. */
export interface CodeintelTouchedSymbol {
  qualified_name: string;
  file_path: string;
  /** Call edges from the symptom down to this symbol. Zero is the symptom. */
  distance: number;
  lines: number;
  /**
   * `true` the body changed, `false` it only moved, `null` the question could
   * not be asked. Three states, not two: render "could not tell" as "unchanged"
   * and a reformat starts looking like evidence.
   */
  body_changed: boolean | null;
}

/** One commit that could have caused the symptom. */
export interface CodeintelSuspect {
  commit: string;
  author: string;
  author_time: number;
  /** `body_changed` | `moved_only` | `unknown` — the primary sort key. */
  evidence: string;
  /**
   * Comparable only against other scores in the same answer. Not a probability
   * and must never be rendered as a percentage.
   */
  score: number;
  nearest_distance: number;
  touched: CodeintelTouchedSymbol[];
}

/** What the analysis examined, so an empty list can be read correctly. */
export interface CodeintelSuspectScope {
  indexed_head: string;
  since: string;
  cone_size: number;
  blamed_symbols: number;
  refusals: string[];
}

export interface CodeintelSuspectsPayload {
  response: CodeintelResponse<CodeintelSuspect>;
  /** Absent when the run was refused before it established a window. */
  scope: CodeintelSuspectScope | null;
}

/**
 * Unwraps the suspects payload, validating the envelope and the scope apart.
 *
 * The scope is optional on the wire and stays optional here rather than being
 * defaulted to zeroes: `cone_size: 0` would say "the cone was empty", which is
 * a measurement, and a run refused before it started made no measurement at
 * all. Those are the two states this whole surface exists to keep separate.
 */
export function parseSuspectsPayload(
  value: unknown,
  command = "cmd_codeintel_suspects",
): CodeintelSuspectsPayload {
  if (!isRecord(value)) {
    throw new Error(`${command} returned no payload`);
  }
  const response = parseCodeintelResponse<CodeintelSuspect>(value.response, command);
  const raw = value.scope;
  if (raw === undefined || raw === null) {
    return { response, scope: null };
  }
  if (!isRecord(raw)) {
    throw new Error(`${command} returned a corrupt scope`);
  }
  const count = (field: string): number => {
    const n = raw[field];
    return typeof n === "number" && Number.isFinite(n) ? Math.max(0, Math.trunc(n)) : 0;
  };
  return {
    response,
    scope: {
      indexed_head: typeof raw.indexed_head === "string" ? raw.indexed_head : "",
      since: typeof raw.since === "string" ? raw.since : "",
      cone_size: count("cone_size"),
      blamed_symbols: count("blamed_symbols"),
      refusals: Array.isArray(raw.refusals)
        ? raw.refusals.filter((r): r is string => typeof r === "string")
        : [],
    },
  };
}
