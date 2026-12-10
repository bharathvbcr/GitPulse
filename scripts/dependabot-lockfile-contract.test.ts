import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";
import { discoverLockfiles } from "./run-dependency-audits.mjs";

/**
 * Every tracked `bun.lock` and `Cargo.lock` directory must have a matching
 * weekly, grouped entry in `.github/dependabot.yml`. Without this contract,
 * adding a new companion package under `packages/` or crate under `crates/`
 * leaves it outside automated dependency updates.
 */
const read = (rel: string) => readFileSync(new URL(`../${rel}`, import.meta.url), "utf8");

type YamlScalar = { kind: "scalar"; value: string; quoted: boolean };
type YamlNode = YamlScalar | { kind: "flow"; text: string; items: string[] | null } | Map<string, YamlNode> | YamlNode[];

function scalarValue(node: YamlNode | undefined): string | null {
  if (!node || typeof node !== "object" || !("kind" in node) || node.kind !== "scalar") return null;
  return node.value;
}

function lockfileToDependabotDir(lockfile: string): string {
  const dir = path.posix.dirname(lockfile);
  return dir === "." ? "/" : `/${dir}`;
}

export interface DependabotEntry {
  ecosystem: string;
  directory: string;
  interval: string | null;
  hasGroups: boolean;
}

export function parseDependabotEntries(yamlText: string): DependabotEntry[] {
  const root = parseWorkflowYaml(yamlText) as YamlNode;
  if (!(root instanceof Map)) throw new Error("dependabot.yml root must be a YAML mapping");
  const updates = root.get("updates");
  if (!Array.isArray(updates)) throw new Error("dependabot.yml must contain an updates sequence");

  return updates.map((entry, index) => {
    if (!(entry instanceof Map)) throw new Error(`dependabot.yml updates[${index}] must be a mapping`);
    const ecosystem = scalarValue(entry.get("package-ecosystem"));
    const directory = scalarValue(entry.get("directory"));
    const schedule = entry.get("schedule");
    const interval = schedule instanceof Map ? scalarValue(schedule.get("interval")) : null;
    const groups = entry.get("groups");
    const hasGroups = groups instanceof Map && groups.size > 0;
    if (!ecosystem || !directory) {
      throw new Error(`dependabot.yml updates[${index}] is missing package-ecosystem or directory`);
    }
    return { ecosystem, directory, interval, hasGroups };
  });
}

export function dependabotParityProblems(
  yamlText: string,
  bunLockfiles: readonly string[],
  cargoLockfiles: readonly string[],
): string[] {
  const entries = parseDependabotEntries(yamlText);
  const problems: string[] = [];

  const checkEcosystem = (ecosystem: "bun" | "cargo", lockfiles: readonly string[]) => {
    for (const lockfile of lockfiles) {
      const expectedDir = lockfileToDependabotDir(lockfile);
      const match = entries.find((e) => e.ecosystem === ecosystem && e.directory === expectedDir);
      if (!match) {
        problems.push(
          `missing .github/dependabot.yml entry for ${lockfile} (expected package-ecosystem: ${ecosystem}, directory: ${expectedDir})`,
        );
        continue;
      }
      if (match.interval !== "weekly") {
        problems.push(`${ecosystem} entry for ${expectedDir} must use schedule.interval: weekly (got ${String(match.interval)})`);
      }
      if (!match.hasGroups) {
        problems.push(`${ecosystem} entry for ${expectedDir} must define grouped updates`);
      }
    }
  };

  checkEcosystem("bun", bunLockfiles);
  checkEcosystem("cargo", cargoLockfiles);
  return problems;
}

describe("Dependabot lockfile parity", () => {
  const dependabotYaml = read(".github/dependabot.yml");
  const { bunLockfiles, cargoLockfiles } = discoverLockfiles();

  it("discovers all 9 tracked lockfiles so the contract cannot pass vacuously", () => {
    expect(bunLockfiles).toContain("bun.lock");
    expect(bunLockfiles).toContain("apps/mobile/bun.lock");
    expect(bunLockfiles).toContain("packages/waylode-core/bun.lock");
    expect(cargoLockfiles).toContain("src-tauri/Cargo.lock");
    expect(cargoLockfiles).toContain("crates/waylode-gate-proxy/Cargo.lock");
    expect(cargoLockfiles).toContain("crates/waylode-worktree/Cargo.lock");
    expect(cargoLockfiles).toContain("src-tauri/crates/waylode-protocol/Cargo.lock");
    expect(cargoLockfiles).toContain("src-tauri/crates/waylode-protocol/fuzz/Cargo.lock");
    expect(cargoLockfiles).toContain("src-tauri/crates/waylode-vt/Cargo.lock");
    expect(bunLockfiles.length + cargoLockfiles.length).toBeGreaterThanOrEqual(9);
  });

  it("covers every discovered bun.lock and Cargo.lock directory with weekly grouped updates", () => {
    expect(dependabotParityProblems(dependabotYaml, bunLockfiles, cargoLockfiles)).toEqual([]);
  });

  describe("the rule fails when a lockfile directory is missing or misconfigured", () => {
    const minimalYaml = [
      "version: 2",
      "updates:",
      "  - package-ecosystem: bun",
      "    directory: /",
      "    schedule:",
      "      interval: weekly",
      "    groups:",
      "      bun-dependencies:",
      "        patterns:",
      '          - "*"',
    ].join("\n");

    it("fails when a companion bun.lock or Cargo.lock is omitted from dependabot.yml", () => {
      const problems = dependabotParityProblems(
        minimalYaml,
        ["bun.lock", "packages/new-pkg/bun.lock"],
        ["crates/new-crate/Cargo.lock"],
      );
      expect(problems).toHaveLength(2);
      expect(problems.join("\n")).toContain("packages/new-pkg/bun.lock");
      expect(problems.join("\n")).toContain("crates/new-crate/Cargo.lock");
    });

    it("fails when an entry omits weekly schedule or groups", () => {
      const ungroupedYaml = [
        "version: 2",
        "updates:",
        "  - package-ecosystem: cargo",
        "    directory: /src-tauri",
        "    schedule:",
        "      interval: monthly",
      ].join("\n");
      const problems = dependabotParityProblems(ungroupedYaml, [], ["src-tauri/Cargo.lock"]);
      expect(problems.join("\n")).toContain("weekly");
      expect(problems.join("\n")).toContain("grouped updates");
    });
  });
});
