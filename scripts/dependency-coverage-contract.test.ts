import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, posix } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";

/**
 * Every tracked `bun.lock` and `Cargo.lock` in the repository must be covered
 * by both `.github/workflows/bun-audit.yml` (the `audit` and `cargo-deny`
 * matrices) and `.github/dependabot.yml` (weekly grouped updates). Without this
 * contract, a new companion package or standalone crate can ship while silently
 * bypassing PR security gates and dependency updates.
 */
const REPO = join(dirname(fileURLToPath(import.meta.url)), "..");

type YamlNode = ReturnType<typeof parseWorkflowYaml>;

function asMap(node: YamlNode | undefined, label: string): Map<string, YamlNode> {
  if (!(node instanceof Map)) {
    throw new Error(`expected YAML mapping for ${label}`);
  }
  return node;
}

function asArray(node: YamlNode | undefined, label: string): YamlNode[] {
  if (!Array.isArray(node)) {
    throw new Error(`expected YAML sequence for ${label}`);
  }
  return node;
}

function asString(node: YamlNode | undefined, label: string): string {
  if (node && typeof node === "object" && "kind" in node && node.kind === "scalar") {
    return node.value;
  }
  throw new Error(`expected YAML scalar for ${label}`);
}

function stringList(node: YamlNode | undefined, label: string): string[] {
  if (node && typeof node === "object" && "kind" in node && node.kind === "flow" && node.items) {
    return node.items;
  }
  return asArray(node, label).map((item, idx) => asString(item, `${label}[${idx}]`));
}

function repoLockfiles(): string[] {
  return execFileSync("git", ["ls-files", "--cached", "--others", "--exclude-standard", "--", "*Cargo.lock", "*bun.lock"], {
    cwd: REPO,
    encoding: "utf8",
    timeout: 10_000,
  })
    .split("\n")
    .filter((line) => line !== "" && !line.includes("node_modules/") && existsSync(join(REPO, line)))
    .sort();
}

function parseAuditMatrices(auditWorkflowYaml: string): {
  bunDirectories: string[];
  cargoManifests: string[];
} {
  const root = asMap(parseWorkflowYaml(auditWorkflowYaml), "bun-audit.yml");
  const jobs = asMap(root.get("jobs"), "bun-audit.yml: jobs");

  const auditJob = asMap(jobs.get("audit"), "bun-audit.yml: jobs.audit");
  const auditStrategy = asMap(auditJob.get("strategy"), "bun-audit.yml: jobs.audit.strategy");
  const auditMatrix = asMap(auditStrategy.get("matrix"), "bun-audit.yml: jobs.audit.strategy.matrix");
  const bunDirectories = stringList(auditMatrix.get("directory"), "bun-audit.yml: jobs.audit.strategy.matrix.directory");

  const cargoJob = asMap(jobs.get("cargo-deny"), "bun-audit.yml: jobs.cargo-deny");
  const cargoStrategy = asMap(cargoJob.get("strategy"), "bun-audit.yml: jobs.cargo-deny.strategy");
  const cargoMatrix = asMap(cargoStrategy.get("matrix"), "bun-audit.yml: jobs.cargo-deny.strategy.matrix");
  const cargoManifests = stringList(
    cargoMatrix.get("manifest-path"),
    "bun-audit.yml: jobs.cargo-deny.strategy.matrix.manifest-path",
  );

  return { bunDirectories, cargoManifests };
}

function parseDependabotUpdates(dependabotYaml: string): Array<{
  ecosystem: string;
  directory: string;
  interval: string;
  hasGroups: boolean;
}> {
  const root = asMap(parseWorkflowYaml(dependabotYaml), "dependabot.yml");
  const updates = asArray(root.get("updates"), "dependabot.yml: updates");
  return updates.map((entry, idx) => {
    const map = asMap(entry, `dependabot.yml: updates[${idx}]`);
    const schedule = asMap(map.get("schedule"), `dependabot.yml: updates[${idx}].schedule`);
    return {
      ecosystem: asString(map.get("package-ecosystem"), `dependabot.yml: updates[${idx}].package-ecosystem`),
      directory: asString(map.get("directory"), `dependabot.yml: updates[${idx}].directory`),
      interval: asString(schedule.get("interval"), `dependabot.yml: updates[${idx}].schedule.interval`),
      hasGroups: map.get("groups") instanceof Map,
    };
  });
}

function dependabotDir(lockPath: string): string {
  const dir = posix.dirname(lockPath);
  return dir === "." ? "/" : `/${dir}`;
}

export function dependencyCoverageProblems(input: {
  lockfiles: string[];
  auditWorkflowYaml: string;
  dependabotYaml: string;
}): string[] {
  const problems: string[] = [];
  const { bunDirectories, cargoManifests } = parseAuditMatrices(input.auditWorkflowYaml);
  const dependabotUpdates = parseDependabotUpdates(input.dependabotYaml);

  const bunMatrixSet = new Set(bunDirectories);
  const cargoMatrixSet = new Set(cargoManifests);

  for (const lockPath of input.lockfiles) {
    const dir = posix.dirname(lockPath);
    const depDir = dependabotDir(lockPath);

    if (lockPath.endsWith("bun.lock")) {
      if (!bunMatrixSet.has(dir)) {
        problems.push(
          `${lockPath}: add "${dir}" to jobs.audit.strategy.matrix.directory in .github/workflows/bun-audit.yml`,
        );
      }
      const dep = dependabotUpdates.find((u) => u.ecosystem === "bun" && u.directory === depDir);
      if (!dep) {
        problems.push(
          `${lockPath}: add a grouped weekly bun update entry for "${depDir}" in .github/dependabot.yml`,
        );
      } else {
        if (dep.interval !== "weekly") {
          problems.push(`${lockPath}: dependabot.yml bun entry for "${depDir}" must use schedule.interval: weekly`);
        }
        if (!dep.hasGroups) {
          problems.push(`${lockPath}: dependabot.yml bun entry for "${depDir}" must configure groups`);
        }
      }
    } else if (lockPath.endsWith("Cargo.lock")) {
      const manifestPath = dir === "." ? "Cargo.toml" : posix.join(dir, "Cargo.toml");
      if (!cargoMatrixSet.has(manifestPath)) {
        problems.push(
          `${lockPath}: add "${manifestPath}" to jobs.cargo-deny.strategy.matrix.manifest-path in .github/workflows/bun-audit.yml`,
        );
      }
      const dep = dependabotUpdates.find((u) => u.ecosystem === "cargo" && u.directory === depDir);
      if (!dep) {
        problems.push(
          `${lockPath}: add a grouped weekly cargo update entry for "${depDir}" in .github/dependabot.yml`,
        );
      } else {
        if (dep.interval !== "weekly") {
          problems.push(`${lockPath}: dependabot.yml cargo entry for "${depDir}" must use schedule.interval: weekly`);
        }
        if (!dep.hasGroups) {
          problems.push(`${lockPath}: dependabot.yml cargo entry for "${depDir}" must configure groups`);
        }
      }
    }
  }

  return problems;
}

describe("dependency audit matrix and Dependabot coverage parity", () => {
  const lockfiles = repoLockfiles();
  const auditWorkflowYaml = readFileSync(join(REPO, ".github", "workflows", "bun-audit.yml"), "utf8");
  const dependabotYaml = readFileSync(join(REPO, ".github", "dependabot.yml"), "utf8");

  it("discovers all tracked bun.lock and Cargo.lock files, so it cannot pass vacuously", () => {
    expect(lockfiles).toContain("bun.lock");
    expect(lockfiles).toContain("apps/mobile/bun.lock");
    expect(lockfiles).toContain("packages/waylode-core/bun.lock");
    expect(lockfiles).toContain("src-tauri/Cargo.lock");
    expect(lockfiles).toContain("crates/waylode-worktree/Cargo.lock");
    expect(lockfiles).toContain("crates/waylode-gate-proxy/Cargo.lock");
    expect(lockfiles).toContain("src-tauri/crates/waylode-vt/Cargo.lock");
    expect(lockfiles).toContain("src-tauri/crates/waylode-protocol/Cargo.lock");
    expect(lockfiles).toContain("src-tauri/crates/waylode-protocol/fuzz/Cargo.lock");
  });

  it("covers every tracked bun.lock and Cargo.lock in both bun-audit.yml and dependabot.yml", () => {
    expect(
      dependencyCoverageProblems({
        lockfiles,
        auditWorkflowYaml,
        dependabotYaml,
      }),
    ).toEqual([]);
  });

  describe("the rule fails on the shapes it is for", () => {
    it("fails when a synthetic bun.lock is missing from bun-audit.yml", () => {
      const syntheticDependabot = `${dependabotYaml}
  - package-ecosystem: bun
    directory: /packages/new-companion
    schedule:
      interval: weekly
    groups:
      bun-dependencies:
        patterns:
          - "*"
`;
      const problems = dependencyCoverageProblems({
        lockfiles: [...lockfiles, "packages/new-companion/bun.lock"],
        auditWorkflowYaml,
        dependabotYaml: syntheticDependabot,
      });
      expect(problems).toHaveLength(1);
      expect(problems[0]).toContain("bun-audit.yml");
      expect(problems[0]).toContain("packages/new-companion");
    });

    it("fails when a synthetic bun.lock is missing from dependabot.yml", () => {
      const syntheticAudit = auditWorkflowYaml.replace(
        '          - "packages/waylode-core"',
        '          - "packages/waylode-core"\n          - "packages/new-companion"',
      );
      const problems = dependencyCoverageProblems({
        lockfiles: [...lockfiles, "packages/new-companion/bun.lock"],
        auditWorkflowYaml: syntheticAudit,
        dependabotYaml,
      });
      expect(problems).toHaveLength(1);
      expect(problems[0]).toContain("dependabot.yml");
      expect(problems[0]).toContain("/packages/new-companion");
    });

    it("fails when a synthetic Cargo.lock is missing from bun-audit.yml", () => {
      const syntheticDependabot = `${dependabotYaml}
  - package-ecosystem: cargo
    directory: /crates/new-crate
    schedule:
      interval: weekly
    groups:
      cargo-dependencies:
        patterns:
          - "*"
`;
      const problems = dependencyCoverageProblems({
        lockfiles: [...lockfiles, "crates/new-crate/Cargo.lock"],
        auditWorkflowYaml,
        dependabotYaml: syntheticDependabot,
      });
      expect(problems).toHaveLength(1);
      expect(problems[0]).toContain("bun-audit.yml");
      expect(problems[0]).toContain("crates/new-crate/Cargo.toml");
    });

    it("fails when a synthetic Cargo.lock is missing from dependabot.yml", () => {
      const syntheticAudit = auditWorkflowYaml.replace(
        '          - "src-tauri/crates/waylode-protocol/fuzz/Cargo.toml"',
        '          - "src-tauri/crates/waylode-protocol/fuzz/Cargo.toml"\n          - "crates/new-crate/Cargo.toml"',
      );
      const problems = dependencyCoverageProblems({
        lockfiles: [...lockfiles, "crates/new-crate/Cargo.lock"],
        auditWorkflowYaml: syntheticAudit,
        dependabotYaml,
      });
      expect(problems).toHaveLength(1);
      expect(problems[0]).toContain("dependabot.yml");
      expect(problems[0]).toContain("/crates/new-crate");
    });

    it("passes when a synthetic lockfile is covered in both bun-audit.yml and dependabot.yml", () => {
      const syntheticAudit = auditWorkflowYaml.replace(
        '          - "src-tauri/crates/waylode-protocol/fuzz/Cargo.toml"',
        '          - "src-tauri/crates/waylode-protocol/fuzz/Cargo.toml"\n          - "crates/new-crate/Cargo.toml"',
      );
      const syntheticDependabot = `${dependabotYaml}
  - package-ecosystem: cargo
    directory: /crates/new-crate
    schedule:
      interval: weekly
    groups:
      cargo-dependencies:
        patterns:
          - "*"
`;
      expect(
        dependencyCoverageProblems({
          lockfiles: [...lockfiles, "crates/new-crate/Cargo.lock"],
          auditWorkflowYaml: syntheticAudit,
          dependabotYaml: syntheticDependabot,
        }),
      ).toEqual([]);
    });
  });
});
