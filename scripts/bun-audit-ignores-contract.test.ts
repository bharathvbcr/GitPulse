import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { buildBunAuditArgs, discoverLockfiles } from "./run-dependency-audits.mjs";

/**
 * `bun audit --ignore=<GHSA>` accepts an advisory the dependency tree cannot
 * clear. An ignore with no reason and no end date is how a gate stops gating,
 * so each entry in `scripts/bun-audit-ignores.json` must name its lockfile,
 * carry a single GHSA id, explain why it is safe, and carry an active
 * `revisitBy` ISO date (`YYYY-MM-DD`) that has not passed.
 *
 * The runner (`scripts/run-dependency-audits.mjs`) must never relax `bun audit`
 * with `--audit-level`, `--prod`, or `--production`, and `.github/workflows/bun-audit.yml`
 * must invoke the shared runner rather than hardcoding flags.
 */
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

const GHSA_ID = /^GHSA-[0-9a-z]{4}-[0-9a-z]{4}-[0-9a-z]{4}$/;
const ISO_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;

export interface BunAuditIgnoreEntry {
  lockfile?: unknown;
  id?: unknown;
  rationale?: unknown;
  revisitBy?: unknown;
}

export interface BunAuditPolicy {
  ignores?: unknown;
}

function isValidCalendarDate(iso: string): boolean {
  const match = ISO_DATE.exec(iso);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const parsed = new Date(Date.UTC(year, month - 1, day));
  return (
    parsed.getUTCFullYear() === year &&
    parsed.getUTCMonth() === month - 1 &&
    parsed.getUTCDate() === day
  );
}

export function policyIgnoreProblems(
  policy: BunAuditPolicy,
  today: Date,
  trackedBunLockfiles?: readonly string[],
): string[] {
  const problems: string[] = [];
  if (!policy || typeof policy !== "object" || !Array.isArray(policy.ignores)) {
    return ['scripts/bun-audit-ignores.json must be a JSON object with an "ignores" array'];
  }

  const seen = new Set<string>();
  policy.ignores.forEach((raw: BunAuditIgnoreEntry, index: number) => {
    const label = `entry #${index + 1}`;
    if (!raw || typeof raw !== "object") {
      problems.push(`${label}: must be an object`);
      return;
    }

    const { lockfile, id, rationale, revisitBy } = raw;
    if (typeof lockfile !== "string" || !lockfile.endsWith("bun.lock") || lockfile.startsWith("/")) {
      problems.push(`${label}: lockfile "${String(lockfile)}" must be a repo-relative path ending in bun.lock`);
    } else if (trackedBunLockfiles && !trackedBunLockfiles.includes(lockfile)) {
      problems.push(`${label}: lockfile "${lockfile}" is not a tracked bun.lock file`);
    }

    if (typeof id !== "string" || !GHSA_ID.test(id)) {
      problems.push(`${label}: id "${String(id)}" is not a single GHSA id`);
    }

    if (typeof lockfile === "string" && typeof id === "string") {
      const key = `${lockfile}::${id}`;
      if (seen.has(key)) problems.push(`${label}: duplicate ignore for ${lockfile} (${id})`);
      seen.add(key);
    }

    if (typeof rationale !== "string" || rationale.trim().length < 10) {
      problems.push(`${label}: rationale must explain why ignoring ${String(id)} is safe`);
    }

    if (typeof revisitBy !== "string" || !isValidCalendarDate(revisitBy)) {
      problems.push(`${label}: revisitBy "${String(revisitBy)}" must be a valid YYYY-MM-DD ISO date`);
    } else if (new Date(`${revisitBy}T23:59:59Z`) < today) {
      problems.push(`${label}: revisitBy date ${revisitBy} for ${String(id)} has passed`);
    }
  });

  return problems;
}

/**
 * Strip `//` and block comments before checking source code for disallowed
 * `bun audit` relaxation flags (`--audit-level`, `--prod`, `--production`).
 */
export function runnerRelaxationProblems(source: string): string[] {
  const withoutComments = source
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/\/\/.*$/gm, "");
  const problems: string[] = [];
  if (/--audit-level\b/.test(withoutComments)) {
    problems.push("scripts/run-dependency-audits.mjs must not pass --audit-level (hides advisories below a severity floor)");
  }
  if (/--prod(?:uction)?\b/.test(withoutComments)) {
    problems.push("scripts/run-dependency-audits.mjs must not pass --prod or --production (skips the dev toolchain)");
  }
  return problems;
}

describe("bun audit ignores", () => {
  const policy = JSON.parse(read("scripts/bun-audit-ignores.json")) as BunAuditPolicy;
  const runnerSource = read("scripts/run-dependency-audits.mjs");
  const workflow = read(".github/workflows/bun-audit.yml");
  const { bunLockfiles } = discoverLockfiles();

  it("every ignored advisory in scripts/bun-audit-ignores.json is a single GHSA id, explained, tracked, and inside its revisitBy date", () => {
    expect(policyIgnoreProblems(policy, new Date(), bunLockfiles)).toEqual([]);
  });

  it("scripts/run-dependency-audits.mjs never passes --audit-level or --prod and only relaxes via scoped --ignore=GHSA-*", () => {
    expect(runnerRelaxationProblems(runnerSource)).toEqual([]);
    const ignores = (policy.ignores as Array<{ lockfile: string; id: string; rationale: string; revisitBy: string }>);
    for (const lockfile of bunLockfiles) {
      const args = buildBunAuditArgs(lockfile, ignores);
      expect(args[0]).toBe("audit");
      for (const flag of args.slice(1)) {
        expect(flag).toMatch(/^--ignore=GHSA-[0-9a-z]{4}-[0-9a-z]{4}-[0-9a-z]{4}$/);
      }
    }
  });

  it(".github/workflows/bun-audit.yml invokes scripts/run-dependency-audits.mjs without inline relaxations", () => {
    expect(workflow).toContain("node scripts/run-dependency-audits.mjs");
    expect(workflow).not.toMatch(/--audit-level\b/);
    expect(workflow).not.toMatch(/--prod(?:uction)?\b/);
  });

  describe("the rule fails on the shapes it is for", () => {
    const today = new Date("2026-11-16T00:00:00Z");
    const validEntry = {
      lockfile: "bun.lock",
      id: "GHSA-gcqx-w48m-w2h4",
      rationale: "deepmerge is dev-only via vite-plugin-svelte and has no patched release.",
      revisitBy: "2027-01-15",
    };

    it("accepts a named, explained, dated ignore", () => {
      expect(policyIgnoreProblems({ ignores: [validEntry] }, today, ["bun.lock"])).toEqual([]);
    });

    it("rejects an ignore with no revisitBy date or an invalid calendar date", () => {
      expect(
        policyIgnoreProblems({ ignores: [{ ...validEntry, revisitBy: undefined }] }, today).join("\n"),
      ).toContain("valid YYYY-MM-DD");
      expect(
        policyIgnoreProblems({ ignores: [{ ...validEntry, revisitBy: "2027-02-30" }] }, today).join("\n"),
      ).toContain("valid YYYY-MM-DD");
    });

    it("rejects an ignore whose revisitBy date has passed", () => {
      expect(
        policyIgnoreProblems({ ignores: [{ ...validEntry, revisitBy: "2026-11-15" }] }, today).join("\n"),
      ).toContain("has passed");
    });

    it("rejects an ignore with missing rationale", () => {
      expect(
        policyIgnoreProblems({ ignores: [{ ...validEntry, rationale: "" }] }, today).join("\n"),
      ).toContain("rationale must explain");
    });

    it("rejects something that is not a single GHSA id", () => {
      expect(
        policyIgnoreProblems({ ignores: [{ ...validEntry, id: "all" }] }, today).join("\n"),
      ).toContain("not a single GHSA id");
    });

    it("rejects a lockfile that is not tracked", () => {
      expect(
        policyIgnoreProblems({ ignores: [{ ...validEntry, lockfile: "removed/bun.lock" }] }, today, ["bun.lock"]).join("\n"),
      ).toContain("not a tracked bun.lock");
    });

    it("rejects duplicate lockfile + id entries", () => {
      expect(
        policyIgnoreProblems({ ignores: [validEntry, validEntry] }, today, ["bun.lock"]).join("\n"),
      ).toContain("duplicate ignore");
    });

    it("rejects --audit-level, --prod, and --production in runner source", () => {
      expect(runnerRelaxationProblems('const args = ["audit", "--audit-level=high"];').join("\n")).toContain("--audit-level");
      expect(runnerRelaxationProblems('const args = ["audit", "--prod"];').join("\n")).toContain("--prod");
      expect(runnerRelaxationProblems('const args = ["audit", "--production"];').join("\n")).toContain("--prod");
    });
  });
});
