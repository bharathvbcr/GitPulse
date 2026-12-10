/**
 * Lightweight facet types and priority normalization for saved task views.
 *
 * Kept outside `taskOrganize.ts` so `taskBoardViews.ts` can sanitize persisted
 * task boards without pulling the full board filtering/sorting engine into
 * startup.
 */
import { numericPriority } from "./taskPriority";

export type DueFilter = "all" | "overdue" | "soon" | "none";

export interface TaskFacet {
  priority: number | "all";
  kind: string | "all";
  owner: string | "all";
  label: string | "all";
  /** A severity as the cards spell it, compared case-insensitively; "" is "no severity". */
  severity: string | "all";
  due: DueFilter;
  /** A repository id the card links to, primary or not. */
  repository: string | "all";
}

export function emptyFacet(): TaskFacet {
  return { priority: "all", kind: "all", owner: "all", label: "all", severity: "all", due: "all", repository: "all" };
}

export function normalizePriority(value: unknown): number | "all" {
  if (value === "all" || value === "" || value == null) return "all";
  return numericPriority(value) ?? "all";
}
