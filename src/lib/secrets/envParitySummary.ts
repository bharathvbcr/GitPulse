/**
 * Pure presentation and state helpers for environment parity and the masked
 * `.env` slide-over drawer. Kept outside Svelte components so every rule is
 * unit-tested directly under Vitest.
 */

import { plural } from "../format";
import type { Verdict } from "./summary";
import type { EnvFileParity, EnvParityReport } from "./envParityTypes";

export type DrawerParityFilter = "all" | "missing" | "extra" | "matched";

export interface DrawerEnvRow {
  key: string;
  line: number | null;
  is_empty: boolean;
  status: "missing" | "extra" | "matched";
}

/** Unique, stable row key for an `EnvFileParity` entry in Health's table. */
export function envFileKey(file: EnvFileParity): string {
  return `${file.worktree_path}\0${file.relative_path}`;
}

/** Display badge metadata for a `.env*` file's `.gitignore` state. */
export function gitignoreBadge(file: EnvFileParity): {
  label: string;
  tone: "ok" | "warn" | "danger" | "neutral";
  hint: string;
} {
  if (file.is_template) {
    return {
      label: "Template",
      tone: "neutral",
      hint: "Template file used as the key baseline; expected to be tracked in Git.",
    };
  }
  switch (file.gitignore_status) {
    case "ignored":
      return {
        label: "Ignored",
        tone: "ok",
        hint: "Matched by .gitignore; Git will not stage or commit this file.",
      };
    case "tracked":
      return {
        label: "Tracked",
        tone: "danger",
        hint: "Tracked in Git's index: secrets here are in history or staged for commit.",
      };
    case "unignored":
      return {
        label: "Unignored",
        tone: "warn",
        hint: "Not matched by .gitignore: a `git add -A` would stage this file.",
      };
    default:
      return {
        label: "Unknown",
        tone: "warn",
        hint: "Git ignore status couldn't be verified.",
      };
  }
}

/** Non-template `.env*` files that are tracked or not ignored by Git. */
export function unignoredEnvFiles(report: EnvParityReport | null): EnvFileParity[] {
  if (!report || !report.ok) return [];
  return report.files.filter(
    (file) =>
      !file.is_template &&
      (file.gitignore_status === "unignored" || file.gitignore_status === "tracked"),
  );
}

/**
 * Escalates the SecretsSection verdict banner when unignored or tracked
 * non-template `.env*` files are detected. Never downgrades an existing
 * `danger` or `warn` verdict.
 */
export function applyEnvParityToVerdict(
  base: Verdict,
  envParity: EnvParityReport | null,
): Verdict {
  const exposed = unignoredEnvFiles(envParity);
  if (exposed.length === 0) return base;

  const sample = exposed
    .slice(0, 3)
    .map((f) => `${f.worktree_name}/${f.relative_path}`)
    .join(", ");
  const more = exposed.length > 3 ? ` (+${exposed.length - 3} more)` : "";
  const warningNote = `${plural(exposed.length, "unignored .env file")} detected (${sample}${more}). Add ignore rules before committing.`;

  if (base.tone === "ok" || base.tone === "neutral") {
    return {
      tone: "warn",
      title: `${plural(exposed.length, "unignored .env file")}`,
      detail: [warningNote, base.detail].filter(Boolean).join(" "),
    };
  }

  return {
    ...base,
    detail: [base.detail, warningNote].filter(Boolean).join(" "),
  };
}

/** Builds the unified list of rows (missing, extra, matched) for the `.env` drawer. */
export function buildDrawerRows(file: EnvFileParity): DrawerEnvRow[] {
  const rows: DrawerEnvRow[] = [];
  for (const key of file.missing_keys) {
    rows.push({
      key,
      line: null,
      is_empty: true,
      status: "missing",
    });
  }
  for (const entry of file.entries) {
    rows.push({
      key: entry.key,
      line: entry.line,
      is_empty: entry.is_empty,
      status: entry.status === "extra" ? "extra" : "matched",
    });
  }
  return rows;
}

export function filterDrawerRows(
  rows: readonly DrawerEnvRow[],
  filter: DrawerParityFilter,
): DrawerEnvRow[] {
  if (filter === "all") return [...rows];
  return rows.filter((row) => row.status === filter);
}

export function drawerFilterCounts(
  rows: readonly DrawerEnvRow[],
): Record<DrawerParityFilter, number> {
  const counts: Record<DrawerParityFilter, number> = {
    all: rows.length,
    missing: 0,
    extra: 0,
    matched: 0,
  };
  for (const row of rows) {
    counts[row.status] += 1;
  }
  return counts;
}

/**
 * Ephemeral in-memory holder for revealed plaintext values and edit drafts
 * inside `EnvFileDrawer.svelte`. Closing the drawer, switching files, or
 * hiding a row clears plaintext strings immediately so nothing lingers.
 */
export interface EnvDrawerMemory {
  revealed: Record<string, string>;
  drafts: Record<string, string>;
  editingKey: string | null;
}

export function createEmptyDrawerMemory(): EnvDrawerMemory {
  return {
    revealed: {},
    drafts: {},
    editingKey: null,
  };
}

export function setRevealedValue(
  memory: EnvDrawerMemory,
  key: string,
  value: string,
): EnvDrawerMemory {
  return {
    ...memory,
    revealed: { ...memory.revealed, [key]: value },
  };
}

export function hideRevealedValue(memory: EnvDrawerMemory, key: string): EnvDrawerMemory {
  if (!(key in memory.revealed) && !(key in memory.drafts) && memory.editingKey !== key) {
    return memory;
  }
  const nextRevealed = { ...memory.revealed };
  delete nextRevealed[key];
  const nextDrafts = { ...memory.drafts };
  delete nextDrafts[key];
  return {
    revealed: nextRevealed,
    drafts: nextDrafts,
    editingKey: memory.editingKey === key ? null : memory.editingKey,
  };
}

/** Immediately purges every revealed plaintext value and edit draft from memory. */
export function purgeDrawerMemory(memory: EnvDrawerMemory): EnvDrawerMemory {
  for (const key of Object.keys(memory.revealed)) {
    memory.revealed[key] = "";
    delete memory.revealed[key];
  }
  for (const key of Object.keys(memory.drafts)) {
    memory.drafts[key] = "";
    delete memory.drafts[key];
  }
  return createEmptyDrawerMemory();
}

/**
 * Replaces a single updated file inside an `EnvParityReport` and recomputes
 * `unignored_count` and `drift_file_count` so the summary table stays in sync.
 */
export function applyUpdatedEnvFile(
  report: EnvParityReport | null,
  updated: EnvFileParity,
): EnvParityReport | null {
  if (!report) return null;
  const targetKey = envFileKey(updated);
  let replaced = false;
  const files = report.files.map((existing) => {
    if (envFileKey(existing) === targetKey) {
      replaced = true;
      return updated;
    }
    return existing;
  });
  if (!replaced) files.push(updated);

  const unignored_count = files.filter(
    (f) => !f.is_template && (f.gitignore_status === "unignored" || f.gitignore_status === "tracked"),
  ).length;
  const drift_file_count = files.filter(
    (f) => !f.is_template && f.missing_keys.length > 0,
  ).length;

  return {
    ...report,
    unignored_count,
    drift_file_count,
    files,
  };
}
