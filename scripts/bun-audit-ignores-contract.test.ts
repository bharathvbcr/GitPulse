import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";

/**
 * `bun audit --ignore=<GHSA>` accepts an advisory the dependency tree cannot
 * clear. An ignore with no reason and no end date is how a gate stops gating,
 * so each one has to be named by id, say why it is safe, and carry a
 * `revisit by YYYY-MM-DD` that has not passed. The same rule the coverage
 * exclusions follow (`scripts/coverage-exclusions-contract.test.ts`).
 *
 * The rule is a function over the workflow text so the self-test can show it
 * failing on the shapes it is for.
 */
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

/** How far above an `--ignore` its explanation may sit, in lines. */
const COMMENT_WINDOW = 14;

export function ignoreProblems(workflow: string, today: Date): string[] {
  const problems: string[] = [];
  const lines = workflow.split("\n");
  lines.forEach((line, index) => {
    if (!/\bbun audit\b/.test(line) || line.trimStart().startsWith("#")) return;
    const flags = [...line.matchAll(/--(ignore|audit-level|prod|production)(?:=(\S+))?/g)];
    for (const [, flag, value] of flags) {
      if (flag === "audit-level") problems.push(`line ${index + 1}: --audit-level=${value} hides every advisory below that severity, not one named advisory`);
      if (flag === "prod" || flag === "production") problems.push(`line ${index + 1}: --${flag} stops auditing the dev toolchain altogether`);
      if (flag === "ignore" && !/^GHSA-[0-9a-z]{4}-[0-9a-z]{4}-[0-9a-z]{4}$/.test(value ?? "")) {
        problems.push(`line ${index + 1}: --ignore=${value} is not a single GHSA id`);
      }
    }
    if (!flags.some(([, flag]) => flag === "ignore")) return;
    const above = lines.slice(Math.max(0, index - COMMENT_WINDOW), index).filter((l) => l.trimStart().startsWith("#")).join("\n");
    const date = /revisit by (\d{4}-\d{2}-\d{2})/.exec(above)?.[1];
    if (!date) problems.push(`line ${index + 1}: an ignored advisory has no "revisit by YYYY-MM-DD" in the comment above it`);
    else if (new Date(`${date}T23:59:59Z`) < today) problems.push(`line ${index + 1}: the ignore's review date ${date} has passed`);
    for (const id of line.matchAll(/--ignore=(GHSA-\S+)/g)) {
      if (!above.includes(id[1])) problems.push(`line ${index + 1}: the comment above never names ${id[1]}`);
    }
  });
  return problems;
}

describe("bun audit ignores", () => {
  const workflow = read(".github/workflows/bun-audit.yml");

  it("every ignored advisory is a single id, explained, and inside its review date", () => {
    expect(ignoreProblems(workflow, new Date())).toEqual([]);
  });

  it("still audits all three Bun lockfile directories and scopes ignores strictly to root", () => {
    const root = parseWorkflowYaml(workflow);
    if (!(root instanceof Map)) throw new Error("expected workflow root mapping");
    const jobs = root.get("jobs");
    if (!(jobs instanceof Map)) throw new Error("expected jobs mapping");
    const auditJob = jobs.get("audit");
    if (!(auditJob instanceof Map)) throw new Error("expected audit job mapping");

    const strategy = auditJob.get("strategy");
    if (!(strategy instanceof Map)) throw new Error("expected strategy mapping");
    const failFast = strategy.get("fail-fast");
    expect(failFast && typeof failFast === "object" && "kind" in failFast && failFast.kind === "scalar" ? failFast.value : undefined).toBe("false");

    const matrix = strategy.get("matrix");
    if (!(matrix instanceof Map)) throw new Error("expected matrix mapping");
    const dirsNode = matrix.get("dir");
    const dirs = Array.isArray(dirsNode)
      ? dirsNode.map((item) => (item && typeof item === "object" && "kind" in item && item.kind === "scalar" ? item.value : ""))
      : [];
    expect(dirs).toEqual([".", "apps/mobile", "packages/waylode-core"]);

    const steps = auditJob.get("steps");
    if (!Array.isArray(steps)) throw new Error("expected audit steps sequence");
    const scalarOf = (node: unknown): string | undefined =>
      node && typeof node === "object" && "kind" in node && node.kind === "scalar" && "value" in node && typeof node.value === "string"
        ? node.value
        : undefined;
    const auditSteps = steps
      .filter((step) => step instanceof Map)
      .map((step) => ({
        ifExpr: scalarOf(step.get("if")),
        workingDirectory: scalarOf(step.get("working-directory")),
        run: scalarOf(step.get("run")),
      }))
      .filter((step) => step.run !== undefined && /^bun audit\b/.test(step.run));

    expect(auditSteps).toHaveLength(2);
    for (const step of auditSteps) {
      expect(step.workingDirectory).toBe("${{ matrix.dir }}");
    }

    const rootStep = auditSteps.find((step) => step.ifExpr === "matrix.dir == '.'");
    const otherStep = auditSteps.find((step) => step.ifExpr === "matrix.dir != '.'");
    expect(rootStep, "root bun audit step scoped to matrix.dir == '.'").toBeDefined();
    expect(otherStep, "non-root bun audit step scoped to matrix.dir != '.'").toBeDefined();
    expect(rootStep?.run).toMatch(/^bun audit(?: --ignore=GHSA-[0-9a-z-]+)+$/);
    expect(otherStep?.run).toBe("bun audit");
  });

  describe("the rule fails on the shapes it is for", () => {
    const withLine = (run: string, comment = "      # revisit by 2027-01-15; GHSA-gcqx-w48m-w2h4 is dev-only.") =>
      `    steps:\n${comment}\n      - name: bun audit\n        run: ${run}\n`;
    const today = new Date("2026-11-16T00:00:00Z");

    it("accepts a named, dated ignore", () => {
      expect(ignoreProblems(withLine("bun audit --ignore=GHSA-gcqx-w48m-w2h4"), today)).toEqual([]);
    });
    it("accepts two named ignores when both are explained and fails when one is unexplained", () => {
      const both = "      # revisit by 2027-01-15; GHSA-gcqx-w48m-w2h4 and GHSA-fc5q-39xc-vjpf are dev-only.";
      const cmd = "bun audit --ignore=GHSA-gcqx-w48m-w2h4 --ignore=GHSA-fc5q-39xc-vjpf";
      expect(ignoreProblems(withLine(cmd, both), today)).toEqual([]);
      expect(ignoreProblems(withLine(cmd), today).join("\n")).toContain("never names GHSA-fc5q-39xc-vjpf");
    });
    it("an ignore with no review date", () => {
      expect(ignoreProblems(withLine("bun audit --ignore=GHSA-gcqx-w48m-w2h4", "      # dev-only GHSA-gcqx-w48m-w2h4"), today).join("\n")).toContain("no \"revisit by");
    });
    it("an ignore whose review date has passed", () => {
      expect(ignoreProblems(withLine("bun audit --ignore=GHSA-gcqx-w48m-w2h4", "      # revisit by 2026-11-15 GHSA-gcqx-w48m-w2h4"), today).join("\n")).toContain("has passed");
    });
    it("an ignore the comment never names", () => {
      expect(ignoreProblems(withLine("bun audit --ignore=GHSA-aaaa-bbbb-cccc"), today).join("\n")).toContain("never names GHSA-aaaa-bbbb-cccc");
    });
    it("a blanket severity floor or a production-only audit", () => {
      expect(ignoreProblems(withLine("bun audit --audit-level=moderate"), today).join("\n")).toContain("hides every advisory below");
      expect(ignoreProblems(withLine("bun audit --prod"), today).join("\n")).toContain("dev toolchain");
    });
    it("something that is not one advisory id", () => {
      expect(ignoreProblems(withLine("bun audit --ignore=all"), today).join("\n")).toContain("not a single GHSA id");
    });
  });
});
