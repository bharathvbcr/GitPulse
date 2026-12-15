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

export interface DeadEvidence {
  sites: number;
  first_path?: string | null;
  first_line?: number | null;
  first_byte?: number | null;
}

export interface CodeintelDeadSymbol {
  symbol_name: string;
  file_path: string;
  confidence: number;
  is_exempt: boolean;
  exemption_reason?: string | null;
}

export interface DiagnosticsDeadSymbol extends CodeintelDeadSymbol {
  evidence?: DeadEvidence | null;
}

export interface DeadClusterReport {
  cluster_id: number;
  members: string[];
  size: number;
  confidence: number;
  reason: string;
}

export interface ExcludedLanguage {
  language: string;
  not_examined: number;
  exempt: number;
  by_reason: Record<string, number>;
}

export interface ExcludedPopulation {
  not_examined: number;
  exempt: number;
  languages: ExcludedLanguage[];
}

export type CloneKind = "exact" | "structural" | "near" | string;

export interface CloneMember {
  symbol_name: string;
  file_path: string;
  span_start?: number;
  span_end?: number;
  block_kind?: string | null;
}

export interface CloneGroup {
  kind: CloneKind;
  signature?: number | string | null;
  min_nodes?: number;
  similarity?: number | null;
  is_block?: boolean;
  members: CloneMember[];
  members_omitted?: number;
}

export interface CloneReport {
  groups: CloneGroup[];
  total: number;
  shown: number;
  truncated: boolean;
  signed_symbols: number;
  unsigned_symbols: number;
  walk_incomplete?: string | null;
}

export interface GodNode {
  id: string;
  path: string;
  name: string;
  degree: number;
  fan_in: number;
  fan_out: number;
  body_nodes?: number | null;
  byte_span?: number | null;
}

export interface CircularImport {
  nodes: string[];
  length: number;
}

export interface Hotspot {
  path: string;
  churn: number;
  fan_in: number;
  call_fan_in?: number;
  symbol_count?: number | null;
  total_body_nodes?: number | null;
  total_symbol_bytes?: number | null;
  score: number;
}

export interface GraphHealthReport {
  god_nodes: GodNode[];
  god_nodes_computed: boolean;
  god_nodes_total: number;
  god_nodes_truncated: boolean;
  circular_imports: CircularImport[];
  circular_imports_computed: boolean;
  circular_imports_total: number;
  circular_imports_truncated: boolean;
  hotspots: Hotspot[];
  hotspots_computed: boolean;
  hotspots_unavailable_reason: string | null;
  hotspots_total: number;
  hotspots_truncated: boolean;
  hotspots_churn_truncated: boolean;
  incomplete_reason: string | null;
}

export interface DiagnosticsReport {
  schema_version: number | null;
  generation_id: number | null;
  scoped_paths: string[];
  dead_symbols: DiagnosticsDeadSymbol[];
  dead_symbols_total: number;
  dead_symbols_truncated: boolean;
  dead_symbols_incomplete: string | null;
  dead_clusters: DeadClusterReport[];
  dead_clusters_computed: boolean;
  dead_clusters_truncated: number;
  dead_clusters_incomplete: string | null;
  excluded: ExcludedPopulation | null;
  clones: CloneReport | null;
  graph_health: GraphHealthReport;
}

export interface SidecarResult<T = unknown> {
  available: boolean;
  reason?: string | null;
  binary?: string | null;
  lookup?: string | null;
  cancelled: boolean;
  payload: T | null;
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

/* ── DevMap sidecar diagnostics & graph health parsers ─────────────────── */

function nonNegInt(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value)
    ? Math.max(0, Math.trunc(value))
    : fallback;
}

function finiteNum(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function optionalNonEmptyString(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : null;
}

export function parseDeadEvidence(raw: unknown): DeadEvidence | null {
  if (!isRecord(raw)) return null;
  return {
    sites: nonNegInt(raw.sites, 0),
    first_path: optionalNonEmptyString(raw.first_path),
    first_line:
      typeof raw.first_line === "number" && Number.isFinite(raw.first_line)
        ? Math.max(1, Math.trunc(raw.first_line))
        : null,
    first_byte:
      typeof raw.first_byte === "number" && Number.isFinite(raw.first_byte)
        ? Math.max(0, Math.trunc(raw.first_byte))
        : null,
  };
}

function parseDeadSymbolRow(raw: unknown): DiagnosticsDeadSymbol | null {
  if (!isRecord(raw)) return null;
  const symbol_name = typeof raw.symbol_name === "string" ? raw.symbol_name : "";
  const file_path = typeof raw.file_path === "string" ? raw.file_path : "";
  if (!symbol_name && !file_path) return null;
  return {
    symbol_name,
    file_path,
    confidence: finiteNum(raw.confidence, 0),
    is_exempt: raw.is_exempt === true,
    exemption_reason: optionalNonEmptyString(raw.exemption_reason),
    evidence: parseDeadEvidence(raw.evidence),
  };
}

export function parseDeadClusters(raw: unknown): DeadClusterReport[] {
  if (!Array.isArray(raw)) return [];
  const clusters: DeadClusterReport[] = [];
  for (let i = 0; i < raw.length; i++) {
    const entry = raw[i];
    if (!isRecord(entry)) continue;
    const members = Array.isArray(entry.members)
      ? entry.members.filter((m): m is string => typeof m === "string" && m.length > 0)
      : [];
    clusters.push({
      cluster_id: nonNegInt(entry.cluster_id, i + 1),
      members,
      size: nonNegInt(entry.size, members.length),
      confidence: finiteNum(entry.confidence, 0),
      reason: typeof entry.reason === "string" ? entry.reason : "",
    });
  }
  return clusters;
}

export function parseExcludedPopulation(raw: unknown): ExcludedPopulation | null {
  if (!isRecord(raw)) return null;
  const languages: ExcludedLanguage[] = [];
  if (Array.isArray(raw.languages)) {
    for (const entry of raw.languages) {
      if (!isRecord(entry)) continue;
      const by_reason: Record<string, number> = {};
      if (isRecord(entry.by_reason)) {
        for (const [key, val] of Object.entries(entry.by_reason)) {
          if (typeof val === "number" && Number.isFinite(val)) {
            by_reason[key] = Math.max(0, Math.trunc(val));
          }
        }
      }
      languages.push({
        language: typeof entry.language === "string" ? entry.language : "",
        not_examined: nonNegInt(entry.not_examined, 0),
        exempt: nonNegInt(entry.exempt, 0),
        by_reason,
      });
    }
  }
  return {
    not_examined: nonNegInt(raw.not_examined, 0),
    exempt: nonNegInt(raw.exempt, 0),
    languages,
  };
}

export function parseCloneReport(raw: unknown): CloneReport | null {
  if (!isRecord(raw)) return null;
  const groupsEnv = isRecord(raw.groups) ? raw.groups : raw;
  const rawItems = Array.isArray(groupsEnv.items)
    ? groupsEnv.items
    : Array.isArray(raw.groups)
      ? raw.groups
      : [];
  const groups: CloneGroup[] = [];
  for (const entry of rawItems) {
    if (!isRecord(entry)) continue;
    const rawMembers = Array.isArray(entry.members) ? entry.members : [];
    const members: CloneMember[] = [];
    for (const member of rawMembers) {
      if (typeof member === "string") {
        members.push({ symbol_name: member, file_path: "" });
      } else if (isRecord(member)) {
        members.push({
          symbol_name: typeof member.symbol_name === "string" ? member.symbol_name : "",
          file_path: typeof member.file_path === "string" ? member.file_path : "",
          ...(typeof member.span_start === "number" ? { span_start: member.span_start } : {}),
          ...(typeof member.span_end === "number" ? { span_end: member.span_end } : {}),
          block_kind: optionalNonEmptyString(member.block_kind),
        });
      }
    }
    groups.push({
      kind: typeof entry.kind === "string" ? entry.kind : "exact",
      signature:
        typeof entry.signature === "number" || typeof entry.signature === "string"
          ? entry.signature
          : null,
      ...(typeof entry.min_nodes === "number" ? { min_nodes: nonNegInt(entry.min_nodes) } : {}),
      similarity:
        typeof entry.similarity === "number" && Number.isFinite(entry.similarity)
          ? entry.similarity
          : null,
      is_block: entry.is_block === true,
      members,
      members_omitted: nonNegInt(entry.members_omitted, 0),
    });
  }
  return {
    groups,
    total: nonNegInt(groupsEnv.total, groups.length),
    shown: nonNegInt(groupsEnv.shown, groups.length),
    truncated: groupsEnv.truncated === true,
    signed_symbols: nonNegInt(raw.signed_symbols, 0),
    unsigned_symbols: nonNegInt(raw.unsigned_symbols, 0),
    walk_incomplete: optionalNonEmptyString(groupsEnv.walk_incomplete),
  };
}

function parseGodNode(raw: unknown): GodNode | null {
  if (!isRecord(raw)) return null;
  const id = typeof raw.id === "string" ? raw.id : typeof raw.path === "string" ? raw.path : "";
  if (!id) return null;
  const path = typeof raw.path === "string" ? raw.path : id;
  const name = typeof raw.name === "string" && raw.name.length > 0 ? raw.name : path;
  return {
    id,
    path,
    name,
    degree: nonNegInt(raw.degree, 0),
    fan_in: nonNegInt(raw.fan_in, 0),
    fan_out: nonNegInt(raw.fan_out, 0),
    body_nodes:
      typeof raw.body_nodes === "number" && Number.isFinite(raw.body_nodes)
        ? Math.max(0, Math.trunc(raw.body_nodes))
        : null,
    byte_span:
      typeof raw.byte_span === "number" && Number.isFinite(raw.byte_span)
        ? Math.max(0, Math.trunc(raw.byte_span))
        : null,
  };
}

function parseCircularImport(raw: unknown): CircularImport | null {
  if (!isRecord(raw)) return null;
  const nodes = Array.isArray(raw.nodes)
    ? raw.nodes.filter((n): n is string => typeof n === "string" && n.length > 0)
    : [];
  if (nodes.length === 0) return null;
  return {
    nodes,
    length: nonNegInt(raw.length, nodes.length),
  };
}

function parseHotspot(raw: unknown): Hotspot | null {
  if (!isRecord(raw)) return null;
  const path = typeof raw.path === "string" ? raw.path : "";
  if (!path) return null;
  return {
    path,
    churn: nonNegInt(raw.churn, 0),
    fan_in: nonNegInt(raw.fan_in, 0),
    call_fan_in: nonNegInt(raw.call_fan_in, 0),
    symbol_count:
      typeof raw.symbol_count === "number" && Number.isFinite(raw.symbol_count)
        ? Math.max(0, Math.trunc(raw.symbol_count))
        : null,
    total_body_nodes:
      typeof raw.total_body_nodes === "number" && Number.isFinite(raw.total_body_nodes)
        ? Math.max(0, Math.trunc(raw.total_body_nodes))
        : null,
    total_symbol_bytes:
      typeof raw.total_symbol_bytes === "number" && Number.isFinite(raw.total_symbol_bytes)
        ? Math.max(0, Math.trunc(raw.total_symbol_bytes))
        : null,
    score: finiteNum(raw.score, 0),
  };
}

/**
 * Defensively parses graph health (`god_nodes`, `circular_imports`, `hotspots`,
 * and provenance flags) across `devmap intel --json`, `devmap diagnostics --json`,
 * and `code_graph.json` viz payload versions.
 */
export function parseGraphHealthPayload(raw: unknown): GraphHealthReport {
  const root = isRecord(raw) ? raw : {};
  const src = isRecord(root.graph_intel) ? root.graph_intel : root;
  const meta = isRecord(src.meta) ? src.meta : isRecord(root.meta) ? root.meta : {};

  const unwrapSection = <T>(
    field: string,
    parseItem: (item: unknown) => T | null,
  ): { items: T[]; total: number; truncated: boolean; computed: boolean } => {
    const val = src[field];
    if (Array.isArray(val)) {
      const items = val.map(parseItem).filter((item): item is T => item !== null);
      const total = nonNegInt(src[`${field}_total`] ?? meta[`${field}_total`], items.length);
      const truncated =
        src[`${field}_truncated`] === true ||
        meta[`${field}_truncated`] === true ||
        total > items.length;
      const computedRaw = src[`${field}_computed`] ?? meta[`${field}_computed`];
      const computed = typeof computedRaw === "boolean" ? computedRaw : true;
      return { items, total, truncated, computed };
    }
    if (isRecord(val)) {
      const rawList = Array.isArray(val.items) ? val.items : [];
      const items = rawList.map(parseItem).filter((item): item is T => item !== null);
      const total = nonNegInt(val.total, items.length);
      const truncated = val.truncated === true || total > items.length;
      const resolution = val.resolution;
      const unavailable = isRecord(resolution) && ("Unavailable" in resolution || "unavailable" in resolution);
      return { items, total, truncated, computed: !unavailable };
    }
    return { items: [], total: 0, truncated: false, computed: false };
  };

  const god = unwrapSection("god_nodes", parseGodNode);
  const cycles = unwrapSection("circular_imports", parseCircularImport);
  const hot = unwrapSection("hotspots", parseHotspot);

  const hotspotsComputedRaw = src.hotspots_computed ?? meta.hotspots_computed;
  const hotspots_computed =
    typeof hotspotsComputedRaw === "boolean" ? hotspotsComputedRaw : hot.computed;
  const hotspots_unavailable_reason = optionalNonEmptyString(
    src.hotspots_unavailable_reason ?? meta.hotspots_unavailable_reason,
  );
  const hotspots_churn_truncated =
    src.hotspots_churn_truncated === true || meta.hotspots_churn_truncated === true;
  const incomplete_reason = optionalNonEmptyString(
    src.incomplete_reason ?? meta.incomplete_reason,
  );

  return {
    god_nodes: god.items,
    god_nodes_computed: god.computed,
    god_nodes_total: god.total,
    god_nodes_truncated: god.truncated,
    circular_imports: cycles.items,
    circular_imports_computed: cycles.computed,
    circular_imports_total: cycles.total,
    circular_imports_truncated: cycles.truncated,
    hotspots: hot.items,
    hotspots_computed,
    hotspots_unavailable_reason,
    hotspots_total: hot.total,
    hotspots_truncated: hot.truncated,
    hotspots_churn_truncated,
    incomplete_reason,
  };
}

export function parseDiagnosticsPayload(raw: unknown): DiagnosticsReport {
  const root = isRecord(raw) ? raw : {};
  const dead = isRecord(root.dead) ? root.dead : root;
  const deadItems = Array.isArray(dead.items)
    ? dead.items.map(parseDeadSymbolRow).filter((r): r is DiagnosticsDeadSymbol => r !== null)
    : [];
  const deadClustersRaw = dead.dead_clusters ?? root.dead_clusters;
  const dead_clusters_computed = Array.isArray(deadClustersRaw);
  const dead_clusters = parseDeadClusters(deadClustersRaw);
  const dead_clusters_truncated = nonNegInt(
    dead.dead_clusters_truncated ?? root.dead_clusters_truncated,
    0,
  );
  const dead_clusters_incomplete = optionalNonEmptyString(
    dead.dead_clusters_incomplete ?? root.dead_clusters_incomplete,
  );

  return {
    schema_version:
      typeof root.schema_version === "number" && Number.isFinite(root.schema_version)
        ? Math.trunc(root.schema_version)
        : null,
    generation_id:
      typeof root.generation_id === "number" && Number.isFinite(root.generation_id)
        ? Math.trunc(root.generation_id)
        : null,
    scoped_paths: Array.isArray(root.scoped_paths)
      ? root.scoped_paths.filter((p): p is string => typeof p === "string")
      : [],
    dead_symbols: deadItems,
    dead_symbols_total: nonNegInt(dead.total, deadItems.length),
    dead_symbols_truncated: dead.truncated === true,
    dead_symbols_incomplete: optionalNonEmptyString(dead.walk_incomplete),
    dead_clusters,
    dead_clusters_computed,
    dead_clusters_truncated,
    dead_clusters_incomplete,
    excluded: parseExcludedPopulation(dead.excluded ?? root.excluded),
    clones: parseCloneReport(root.clones),
    graph_health: parseGraphHealthPayload(root),
  };
}

function parseSidecarEnvelope<T>(
  raw: unknown,
  command: string,
  parsePayload: (payload: unknown) => T,
): SidecarResult<T> {
  if (!isRecord(raw) || typeof raw.available !== "boolean") {
    throw new Error(`${command} returned a corrupt sidecar envelope`);
  }
  const available = raw.available;
  const reason = boundReason(optionalString(raw.reason));
  const binary = optionalString(raw.binary) ?? null;
  const lookup = optionalString(raw.lookup) ?? null;
  const cancelled = raw.cancelled === true;
  if (!available) {
    return {
      available: false,
      reason: reason ?? `${command} unavailable`,
      binary,
      lookup,
      cancelled,
      payload: null,
    };
  }
  if (!isRecord(raw.payload)) {
    return {
      available: false,
      reason: `${command} returned no structured payload`,
      binary,
      lookup,
      cancelled: false,
      payload: null,
    };
  }
  return {
    available: true,
    reason,
    binary,
    lookup,
    cancelled: false,
    payload: parsePayload(raw.payload),
  };
}

export function parseSidecarDiagnostics(
  raw: unknown,
  command = "cmd_devmap_diagnostics",
): SidecarResult<DiagnosticsReport> {
  return parseSidecarEnvelope(raw, command, parseDiagnosticsPayload);
}

export function parseSidecarGraphHealth(
  raw: unknown,
  command = "cmd_devmap_graph_health",
): SidecarResult<GraphHealthReport> {
  return parseSidecarEnvelope(raw, command, parseGraphHealthPayload);
}
