/**
 * Deterministic code-change fingerprinting and cross-worktree / cross-agent
 * collision detection insights for the desktop Agent Control Plane.
 *
 * Every agent's live modified-file footprint is distilled into a compact,
 * order-invariant FNV-1a fingerprint (`fp-xxxxxxxx`) plus a path-only digest.
 * Comparing fingerprints across concurrent agents and merging them with
 * authoritative `InsightsSnapshot.collisions` (`EntityCollisionVerdict`,
 * `shared_worktrees`, `file_claims`) surfaces overlapping edits early without
 * hiding incomplete or unscanned collision coverage.
 */

import type {
  CollisionItem,
  CollisionRisk,
  EntityCollisionKind,
  FileClaim,
  InsightsSnapshot,
} from "../insights/types";
import { identityKey, type PathIdentityOptions } from "../repos/paths";
import type { PlaneProbe } from "./plane";

export type ModifiedFileSource = "hook" | "claim" | "mavi" | "collision";

export interface LiveModifiedFile {
  /** Normalized repository-relative path using `/` separators. */
  readonly path: string;
  /** Porcelain / edit status code when known (`M`, `A`, `D`, `??`, `applied`, `proposed`, etc.). */
  readonly status: string | null;
  /** Added line count when measured; null when unmeasured. */
  readonly added: number | null;
  /** Removed line count when measured; null when unmeasured. */
  readonly removed: number | null;
  /** True when the file is a plan or auxiliary artifact rather than source code. */
  readonly artifact: boolean;
  /** Where this file entry was observed. */
  readonly source: ModifiedFileSource;
  /** Number of times this path was touched in the live session. */
  readonly touchCount: number;
  /** Epoch ms when last touched/observed, or null when unknown. */
  readonly lastTouchedAt: number | null;
  /** Symbols involved when entity-level collision analysis ran. */
  readonly symbols?: readonly string[];
  /** Closed [start, end] line ranges when line-level contention was detected. */
  readonly contendedLines?: readonly [number, number][];
}

export type FingerprintDelta = "empty" | "changed" | "steady";

export interface ChangeFingerprint {
  /** Compact deterministic digest over paths, statuses, churn, and symbols (`fp-xxxxxxxx`), or `fp-empty`. */
  readonly digest: string;
  /** Deterministic digest over the canonical sorted file paths only. */
  readonly pathDigest: string;
  /** Number of distinct non-artifact modified files included in the fingerprint. */
  readonly fileCount: number;
  /** Total measured added lines across fingerprinted files. */
  readonly totalAdded: number;
  /** Total measured removed lines across fingerprinted files. */
  readonly totalRemoved: number;
  /** Canonical sorted relative paths (excluding pure plan artifacts). */
  readonly paths: readonly string[];
  /** Whether the digest changed compared to the previous observation. */
  readonly delta: FingerprintDelta;
}

export type CollisionSeverity = "critical" | "high" | "medium" | "low";

export type CollisionInsightKind =
  | EntityCollisionKind
  | "shared_worktree"
  | "live_overlap"
  | "declared_claim";

export interface CollisionPartyInfo {
  readonly agentId: string | null;
  readonly label: string;
  readonly worktreePath: string;
  readonly branch: string | null;
  readonly kind: string;
  readonly fingerprint: string | null;
}

export interface CollisionInsight {
  readonly id: string;
  readonly repoPath: string;
  readonly repoLabel: string;
  readonly path: string;
  readonly severity: CollisionSeverity;
  readonly kind: CollisionInsightKind;
  readonly reason: string;
  readonly sharedSymbols: readonly string[];
  readonly contendedLines: readonly [number, number][];
  readonly parties: readonly CollisionPartyInfo[];
  readonly source: "snapshot" | "fingerprint" | "both";
}

export interface CollisionCoverage {
  readonly scanComplete: boolean;
  readonly scannedWorktrees: number;
  readonly unscannedWorktrees: number;
  readonly failedWorktrees: number;
  readonly truncated: boolean;
  readonly sessionsOk: boolean;
  readonly errors: readonly string[];
}

export interface FingerprintAgentInput {
  readonly id: string;
  readonly label: string;
  readonly repoPath: string;
  readonly repoLabel: string;
  readonly worktreePath: string;
  readonly branch: string | null;
  readonly kind: string;
  readonly files: readonly LiveModifiedFile[];
  readonly fingerprint: ChangeFingerprint;
}

const FNV_OFFSET_A = 0x811c9dc5;
const FNV_PRIME_A = 0x01000193;
const FNV_OFFSET_B = 0x9e3779b9;
const FNV_PRIME_B = 0x85ebca6b;

function fnvMix(input: string, offset: number, prime: number): number {
  let hash = offset >>> 0;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, prime) >>> 0;
  }
  return hash >>> 0;
}

function shortHash(input: string): string {
  const a = fnvMix(input, FNV_OFFSET_A, FNV_PRIME_A).toString(16).padStart(8, "0");
  const b = fnvMix(input, FNV_OFFSET_B, FNV_PRIME_B).toString(16).padStart(8, "0");
  return `${a.slice(0, 4)}${b.slice(0, 4)}`;
}

/** Normalizes a repository-relative path to POSIX `/` separators without leading `./`. */
export function normalizeRelativePath(raw: string): string {
  return raw
    .trim()
    .replace(/\\/g, "/")
    .replace(/^\.\/+/, "")
    .replace(/\/+/g, "/");
}

/**
 * Computes a deterministic, order-invariant code-change fingerprint for an
 * agent's live modified-file footprint.
 *
 * Plan artifacts (`artifact: true`) are excluded from the code fingerprint so
 * updating a scratch plan does not trigger false code-change churn.
 */
export function computeChangeFingerprint(
  files: readonly LiveModifiedFile[],
  previousDigest: string | null = null,
): ChangeFingerprint {
  const byPath = new Map<string, LiveModifiedFile>();
  for (const file of files) {
    if (file.artifact) continue;
    const norm = normalizeRelativePath(file.path);
    if (!norm) continue;
    const prev = byPath.get(norm);
    if (!prev) {
      byPath.set(norm, { ...file, path: norm });
    } else {
      byPath.set(norm, {
        ...prev,
        status: file.status ?? prev.status,
        added: file.added !== null ? Math.max(prev.added ?? 0, file.added) : prev.added,
        removed: file.removed !== null ? Math.max(prev.removed ?? 0, file.removed) : prev.removed,
        touchCount: Math.max(prev.touchCount, file.touchCount),
        symbols:
          file.symbols && file.symbols.length > 0
            ? [...new Set([...(prev.symbols ?? []), ...file.symbols])].sort()
            : prev.symbols,
      });
    }
  }

  const paths = [...byPath.keys()].sort((a, b) => a.localeCompare(b));
  if (paths.length === 0) {
    return {
      digest: "fp-empty",
      pathDigest: "fp-empty",
      fileCount: 0,
      totalAdded: 0,
      totalRemoved: 0,
      paths: [],
      delta: "empty",
    };
  }

  let totalAdded = 0;
  let totalRemoved = 0;
  const fullParts: string[] = [];
  for (const path of paths) {
    const file = byPath.get(path)!;
    if (file.added !== null) totalAdded += file.added;
    if (file.removed !== null) totalRemoved += file.removed;
    const syms = file.symbols && file.symbols.length > 0 ? [...file.symbols].sort().join(",") : "";
    fullParts.push(`${path}|${file.status ?? ""}|${file.added ?? ""}|${file.removed ?? ""}|${syms}`);
  }

  const digest = `fp-${shortHash(fullParts.join("\n"))}`;
  const pathDigest = `fp-${shortHash(paths.join("\n"))}`;
  const delta: FingerprintDelta =
    previousDigest === null || previousDigest === "fp-empty"
      ? "changed"
      : previousDigest === digest
        ? "steady"
        : "changed";

  return {
    digest,
    pathDigest,
    fileCount: paths.length,
    totalAdded,
    totalRemoved,
    paths,
    delta,
  };
}

const SEVERITY_RANK: Record<CollisionSeverity, number> = {
  critical: 0,
  high: 1,
  medium: 2,
  low: 3,
};

export function severityForKind(kind: CollisionInsightKind): CollisionSeverity {
  switch (kind) {
    case "shared_symbol":
    case "contended_line":
      return "critical";
    case "file_level":
    case "shared_worktree":
    case "live_overlap":
      return "high";
    case "declared_claim":
      return "medium";
    case "disjoint_symbols":
      return "low";
  }
}

export function collisionKindLabel(kind: CollisionInsightKind): string {
  switch (kind) {
    case "shared_symbol":
      return "Shared symbol";
    case "contended_line":
      return "Contended lines";
    case "file_level":
      return "File overlap";
    case "disjoint_symbols":
      return "Disjoint symbols";
    case "shared_worktree":
      return "Shared worktree";
    case "live_overlap":
      return "Live edit overlap";
    case "declared_claim":
      return "Planned overlap";
  }
}

export function formatContendedLines(ranges: readonly [number, number][]): string {
  if (ranges.length === 0) return "";
  return ranges.map(([start, end]) => (start === end ? `L${start}` : `L${start}-${end}`)).join(", ");
}

function repoKeyOf(path: string, pathOpts: PathIdentityOptions): string {
  return identityKey(path, pathOpts) || path;
}

function defaultReasonFor(
  kind: CollisionInsightKind,
  sharedSymbols: readonly string[],
  contendedLines: readonly [number, number][],
  partyCount: number,
): string {
  if (kind === "shared_symbol") {
    return sharedSymbols.length > 0
      ? `Concurrent edits touch shared symbol${sharedSymbols.length === 1 ? "" : "s"}: ${sharedSymbols.join(", ")}.`
      : "Concurrent edits touch the same symbol across worktrees.";
  }
  if (kind === "contended_line") {
    const lines = formatContendedLines(contendedLines);
    return lines
      ? `Edits overlap on ${lines} across worktrees.`
      : "Edits overlap on the same lines across worktrees.";
  }
  if (kind === "disjoint_symbols") {
    return "Same file modified in multiple worktrees, but edits touch disjoint symbols.";
  }
  if (kind === "shared_worktree") {
    return `${partyCount} live agents are sharing one worktree while editing this file.`;
  }
  if (kind === "declared_claim") {
    return `${partyCount} agents declared overlapping plans for this file.`;
  }
  if (kind === "live_overlap") {
    return `${partyCount} active agents touched this file across worktrees (detected via live fingerprint).`;
  }
  return `Modified concurrently across ${partyCount} worktrees.`;
}

function mergeParties(
  existing: readonly CollisionPartyInfo[],
  incoming: readonly CollisionPartyInfo[],
  pathOpts: PathIdentityOptions,
): CollisionPartyInfo[] {
  const byKey = new Map<string, CollisionPartyInfo>();
  const add = (party: CollisionPartyInfo) => {
    const key = party.agentId
      ? `agent:${party.agentId}`
      : `wt:${repoKeyOf(party.worktreePath, pathOpts)}:${party.kind}`;
    const prev = byKey.get(key);
    if (!prev) {
      byKey.set(key, party);
    } else {
      byKey.set(key, {
        agentId: prev.agentId ?? party.agentId,
        label: prev.label || party.label,
        worktreePath: prev.worktreePath || party.worktreePath,
        branch: prev.branch ?? party.branch,
        kind: prev.kind || party.kind,
        fingerprint: prev.fingerprint ?? party.fingerprint,
      });
    }
  };
  existing.forEach(add);
  incoming.forEach(add);
  return [...byKey.values()];
}

function pickHigherKind(a: CollisionInsightKind, b: CollisionInsightKind): CollisionInsightKind {
  return SEVERITY_RANK[severityForKind(a)] <= SEVERITY_RANK[severityForKind(b)] ? a : b;
}

function snapshotCollisionCoverage(probes: readonly PlaneProbe[]): CollisionCoverage {
  let scanComplete = true;
  let scannedWorktrees = 0;
  let unscannedWorktrees = 0;
  let failedWorktrees = 0;
  let truncated = false;
  let sessionsOk = true;
  const errors: string[] = [];

  for (const probe of probes) {
    if (probe.skipped) {
      scanComplete = false;
      errors.push(`${probe.label}: collision scan skipped (${probe.skipReason || "cap"}).`);
      continue;
    }
    if (probe.error || !probe.snapshot) {
      scanComplete = false;
      errors.push(`${probe.label}: ${probe.error || "snapshot unavailable"}.`);
      continue;
    }
    const c: CollisionRisk = probe.snapshot.collisions;
    scannedWorktrees += c.scanned_worktrees;
    unscannedWorktrees += c.unscanned_worktrees;
    failedWorktrees += c.failed_worktrees;
    if (c.truncated) truncated = true;
    if (!c.sessions_ok) {
      sessionsOk = false;
      scanComplete = false;
      if (c.sessions_error) errors.push(`${probe.label}: ${c.sessions_error}`);
    }
    if (!c.ok || c.unscanned_worktrees > 0 || c.failed_worktrees > 0 || c.truncated) {
      scanComplete = false;
      if (!c.ok && c.error) errors.push(`${probe.label}: ${c.error}`);
    }
  }

  return {
    scanComplete,
    scannedWorktrees,
    unscannedWorktrees,
    failedWorktrees,
    truncated,
    sessionsOk,
    errors,
  };
}

/**
 * Merges authoritative `InsightsSnapshot.collisions` (worktree overlaps,
 * entity verdicts, shared worktrees, file claims) with live real-time
 * fingerprint path overlaps across concurrent agents.
 */
export function detectCollisionInsights(
  agents: readonly FingerprintAgentInput[],
  probes: readonly PlaneProbe[],
  pathOpts: PathIdentityOptions,
): { collisions: CollisionInsight[]; coverage: CollisionCoverage } {
  const coverage = snapshotCollisionCoverage(probes);
  const byKey = new Map<string, CollisionInsight>();

  // Index agents by normalized worktree path for enriching snapshot parties.
  const agentsByWorktree = new Map<string, FingerprintAgentInput[]>();
  for (const agent of agents) {
    const wtKey = repoKeyOf(agent.worktreePath || agent.repoPath, pathOpts);
    if (!wtKey) continue;
    const list = agentsByWorktree.get(wtKey) ?? [];
    list.push(agent);
    agentsByWorktree.set(wtKey, list);
  }

  function upsert(insight: CollisionInsight): void {
    const prev = byKey.get(insight.id);
    if (!prev) {
      byKey.set(insight.id, insight);
      return;
    }
    const kind = pickHigherKind(prev.kind, insight.kind);
    const severity = severityForKind(kind);
    const sharedSymbols = [...new Set([...prev.sharedSymbols, ...insight.sharedSymbols])].sort();
    const contendedLines = prev.contendedLines.length > 0 ? prev.contendedLines : insight.contendedLines;
    const parties = mergeParties(prev.parties, insight.parties, pathOpts);
    const source = prev.source === insight.source ? prev.source : "both";
    const reason =
      prev.source === "snapshot" && SEVERITY_RANK[prev.severity] <= SEVERITY_RANK[insight.severity]
        ? prev.reason
        : insight.reason || prev.reason;
    byKey.set(insight.id, {
      ...prev,
      kind,
      severity,
      reason,
      sharedSymbols,
      contendedLines,
      parties,
      source,
    });
  }

  // 1. Authoritative snapshot collisions (worktree items, shared worktrees, claims)
  for (const probe of probes) {
    const snap: InsightsSnapshot | null = probe.snapshot;
    if (!snap) continue;
    const rKey = repoKeyOf(snap.repo_path || probe.path, pathOpts);
    const repoPath = snap.repo_path || probe.path;
    const repoLabel = probe.label;

    for (const item of snap.collisions.items as CollisionItem[]) {
      const normPath = normalizeRelativePath(item.path);
      if (!normPath) continue;
      const entity = item.entity;
      const kind: CollisionInsightKind = entity?.kind ?? "file_level";
      const sharedSymbols = entity?.shared_symbols ? [...entity.shared_symbols] : [];
      const contendedLines = entity?.contended_lines ? [...entity.contended_lines] : [];
      const parties: CollisionPartyInfo[] = item.worktrees.map((party) => {
        const wtKey = repoKeyOf(party.path, pathOpts);
        const matched = agentsByWorktree.get(wtKey)?.[0] ?? null;
        return {
          agentId: matched?.id ?? null,
          label: matched?.label || party.branch || party.path.split(/[\\/]/).pop() || party.path,
          worktreePath: party.path,
          branch: party.branch,
          kind: party.agent_kind || matched?.kind || "agent",
          fingerprint: matched?.fingerprint.digest ?? null,
        };
      });
      upsert({
        id: `${rKey}\0${normPath}`,
        repoPath,
        repoLabel,
        path: normPath,
        severity: severityForKind(kind),
        kind,
        reason: entity?.reason || defaultReasonFor(kind, sharedSymbols, contendedLines, parties.length),
        sharedSymbols,
        contendedLines,
        parties,
        source: "snapshot",
      });
    }

    for (const shared of snap.collisions.shared_worktrees) {
      const wtKey = repoKeyOf(shared.path, pathOpts);
      const matchedAgents = agentsByWorktree.get(wtKey) ?? [];
      const parties: CollisionPartyInfo[] =
        matchedAgents.length >= 2
          ? matchedAgents.map((a) => ({
              agentId: a.id,
              label: a.label,
              worktreePath: a.worktreePath,
              branch: a.branch ?? shared.branch,
              kind: a.kind,
              fingerprint: a.fingerprint.digest,
            }))
          : shared.sessions.map((s) => ({
              agentId: null,
              label: `${s.kind} (pid ${s.pid})`,
              worktreePath: shared.path,
              branch: shared.branch,
              kind: s.kind,
              fingerprint: null,
            }));
      for (const filePath of shared.files) {
        const normPath = normalizeRelativePath(filePath);
        if (!normPath) continue;
        upsert({
          id: `${rKey}\0${normPath}`,
          repoPath,
          repoLabel,
          path: normPath,
          severity: severityForKind("shared_worktree"),
          kind: "shared_worktree",
          reason: defaultReasonFor("shared_worktree", [], [], parties.length),
          sharedSymbols: [],
          contendedLines: [],
          parties,
          source: "snapshot",
        });
      }
    }

    // Check overlapping declared/observed file claims across distinct worktrees/sessions
    const claims = snap.collisions.file_claims ?? [];
    if (claims.length >= 2) {
      const claimsByPath = new Map<string, FileClaim[]>();
      for (const claim of claims) {
        const normPath = normalizeRelativePath(claim.path);
        if (!normPath) continue;
        const list = claimsByPath.get(normPath) ?? [];
        list.push(claim);
        claimsByPath.set(normPath, list);
      }
      for (const [normPath, list] of claimsByPath) {
        const distinctOwners = new Map<string, FileClaim>();
        for (const claim of list) {
          const ownerKey = `${repoKeyOf(claim.worktree, pathOpts)}:${claim.session_id ?? claim.run_id ?? ""}`;
          if (!distinctOwners.has(ownerKey)) distinctOwners.set(ownerKey, claim);
        }
        if (distinctOwners.size < 2) continue;
        const allDeclared = [...distinctOwners.values()].every((c) => c.source === "declared");
        const kind: CollisionInsightKind = allDeclared ? "declared_claim" : "file_level";
        const parties: CollisionPartyInfo[] = [...distinctOwners.values()].map((claim) => {
          const wtKey = repoKeyOf(claim.worktree, pathOpts);
          const matched = agentsByWorktree.get(wtKey)?.[0] ?? null;
          return {
            agentId: matched?.id ?? null,
            label: matched?.label || claim.run_id || claim.session_id || claim.worktree.split(/[\\/]/).pop() || "Agent",
            worktreePath: claim.worktree,
            branch: matched?.branch ?? null,
            kind: matched?.kind ?? "agent",
            fingerprint: matched?.fingerprint.digest ?? null,
          };
        });
        upsert({
          id: `${rKey}\0${normPath}`,
          repoPath,
          repoLabel,
          path: normPath,
          severity: severityForKind(kind),
          kind,
          reason: defaultReasonFor(kind, [], [], parties.length),
          sharedSymbols: [],
          contendedLines: [],
          parties,
          source: "snapshot",
        });
      }
    }
  }

  // 2. Real-time cross-agent / cross-worktree fingerprint path overlaps
  const byRepoAndFile = new Map<string, { repoPath: string; repoLabel: string; path: string; agents: FingerprintAgentInput[] }>();
  for (const agent of agents) {
    if (!agent.repoPath || agent.fingerprint.paths.length === 0) continue;
    const rKey = repoKeyOf(agent.repoPath, pathOpts);
    for (const filePath of agent.fingerprint.paths) {
      const key = `${rKey}\0${filePath}`;
      const bucket = byRepoAndFile.get(key) ?? {
        repoPath: agent.repoPath,
        repoLabel: agent.repoLabel,
        path: filePath,
        agents: [],
      };
      if (!bucket.agents.some((a) => a.id === agent.id)) {
        bucket.agents.push(agent);
      }
      byRepoAndFile.set(key, bucket);
    }
  }

  for (const [id, bucket] of byRepoAndFile) {
    if (bucket.agents.length < 2) continue;
    const distinctWorktrees = new Set(bucket.agents.map((a) => repoKeyOf(a.worktreePath || a.repoPath, pathOpts)));
    const kind: CollisionInsightKind = distinctWorktrees.size === 1 ? "shared_worktree" : "live_overlap";
    const parties: CollisionPartyInfo[] = bucket.agents.map((a) => ({
      agentId: a.id,
      label: a.label,
      worktreePath: a.worktreePath,
      branch: a.branch,
      kind: a.kind,
      fingerprint: a.fingerprint.digest,
    }));
    upsert({
      id,
      repoPath: bucket.repoPath,
      repoLabel: bucket.repoLabel,
      path: bucket.path,
      severity: severityForKind(kind),
      kind,
      reason: defaultReasonFor(kind, [], [], parties.length),
      sharedSymbols: [],
      contendedLines: [],
      parties,
      source: "fingerprint",
    });
  }

  const collisions = [...byKey.values()].sort(
    (a, b) =>
      SEVERITY_RANK[a.severity] - SEVERITY_RANK[b.severity] ||
      a.repoLabel.localeCompare(b.repoLabel) ||
      a.path.localeCompare(b.path),
  );

  return { collisions, coverage };
}
