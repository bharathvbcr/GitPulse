import type { CollisionItem, EntityCollisionVerdict, FileClaim } from "../insights/types";
import { agentKind } from "./agentWorktree";

export type VerdictTone = "danger" | "warn" | "neutral";

export interface CollisionVerdictBadge {
  readonly label: string;
  readonly tone: VerdictTone;
  readonly title: string;
}

export interface CollisionVerdictBreakdown {
  readonly sharedSymbol: number;
  readonly contendedLine: number;
  readonly disjointSymbols: number;
  readonly fileLevel: number;
}

/** Formats closed [start, end] line ranges into compact human labels (e.g. `918-934`). */
export function formatContendedLines(ranges?: readonly [number, number][]): string {
  if (!ranges || ranges.length === 0) return "";
  return ranges
    .slice(0, 3)
    .map(([start, end]) => (start === end ? `${start}` : `${start}-${end}`))
    .join(", ");
}

/** Maps a symbol-level collision verdict to its compact row badge and hover explanation. */
export function collisionVerdictBadge(verdict: EntityCollisionVerdict): CollisionVerdictBadge {
  const title = verdict.reason || verdict.path;
  switch (verdict.kind) {
    case "shared_symbol": {
      const symbols = verdict.shared_symbols.slice(0, 2).join(", ");
      const extra = verdict.shared_symbols.length > 2 ? ` +${verdict.shared_symbols.length - 2}` : "";
      return {
        label: symbols ? `Shared symbol: ${symbols}${extra}` : "Shared symbol",
        tone: "danger",
        title,
      };
    }
    case "contended_line": {
      const lines = formatContendedLines(verdict.contended_lines);
      return {
        label: lines ? `Contended line: ${lines}` : "Contended line",
        tone: "warn",
        title,
      };
    }
    case "disjoint_symbols":
      return {
        label: "Disjoint symbols",
        tone: "neutral",
        title,
      };
    case "file_level":
    default: {
      const diverged = /diverged head/i.test(verdict.reason);
      return {
        label: diverged ? "File level: diverged HEAD" : "File level",
        tone: "neutral",
        title,
      };
    }
  }
}

function claimOwnerLabel(claim: FileClaim, item: CollisionItem): string {
  const matchingParty = item.worktrees.find((party) => party.path === claim.worktree);
  if (matchingParty?.agent_kind) return matchingParty.agent_kind;
  const fromPath = agentKind(claim.worktree);
  if (fromPath) return fromPath;
  if (matchingParty?.branch) return matchingParty.branch;
  if (claim.run_id) return claim.run_id;
  if (claim.session_id) return claim.session_id;
  const tail = claim.worktree.split(/[\\/]/).filter(Boolean).pop();
  return tail || claim.worktree;
}

/** Returns deduplicated active claim owner labels for one overlapping file path. */
export function claimOwnersForItem(item: CollisionItem, claims?: readonly FileClaim[]): string[] {
  if (!claims || claims.length === 0) return [];
  const seen = new Set<string>();
  const owners: string[] = [];
  for (const claim of claims) {
    if (claim.path !== item.path) continue;
    const owner = claimOwnerLabel(claim, item);
    if (!owner || seen.has(owner)) continue;
    seen.add(owner);
    owners.push(owner);
  }
  return owners;
}

/** Counts overlapping items by verdict kind; unclassified items count as file-level notices. */
export function summarizeCollisionVerdicts(
  items: readonly CollisionItem[],
  verdicts: Readonly<Record<string, EntityCollisionVerdict>> = {},
): CollisionVerdictBreakdown {
  let sharedSymbol = 0;
  let contendedLine = 0;
  let disjointSymbols = 0;
  let fileLevel = 0;
  for (const item of items) {
    const entity = verdicts[item.path] ?? item.entity;
    switch (entity?.kind) {
      case "shared_symbol":
        sharedSymbol += 1;
        break;
      case "contended_line":
        contendedLine += 1;
        break;
      case "disjoint_symbols":
        disjointSymbols += 1;
        break;
      default:
        fileLevel += 1;
        break;
    }
  }
  return { sharedSymbol, contendedLine, disjointSymbols, fileLevel };
}

/** Summarizes confirmed symbol conflicts versus file-level notices for the DockHeader tooltip. */
export function formatCollisionBreakdown(breakdown: CollisionVerdictBreakdown): string {
  const parts: string[] = [];
  if (breakdown.sharedSymbol > 0) {
    parts.push(`${breakdown.sharedSymbol} shared ${breakdown.sharedSymbol === 1 ? "symbol" : "symbols"}`);
  }
  if (breakdown.contendedLine > 0) {
    parts.push(`${breakdown.contendedLine} contended ${breakdown.contendedLine === 1 ? "line" : "lines"}`);
  }
  if (breakdown.disjointSymbols > 0) {
    parts.push(`${breakdown.disjointSymbols} disjoint ${breakdown.disjointSymbols === 1 ? "symbol" : "symbols"}`);
  }
  if (breakdown.fileLevel > 0) {
    parts.push(`${breakdown.fileLevel} file-level ${breakdown.fileLevel === 1 ? "notice" : "notices"}`);
  }
  return parts.join(", ");
}
