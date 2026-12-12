import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { posix } from "node:path";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";

/**
 * Every tracked first-party dependency manifest (`bun.lock`, `Cargo.lock`,
 * `go.mod`) must be covered by both `.github/workflows/bun-audit.yml` (path
 * triggers + audit job) and `.github/dependabot.yml` (grouped weekly updates).
 *
 * Adding a new standalone package, crate, or Go module without registering it
 * in both files fails this contract before merge. Non-shipped or isolated
 * manifests that are intentionally excluded must be listed in
 * `EXCLUDED_MANIFESTS` with a reason, and the test verifies those exclusions
 * remain valid rather than silently drifting.
 */

const REPO = new URL("..", import.meta.url);
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

type YamlNode =
  | { kind: "scalar"; value: string; quoted: boolean }
  | { kind: "flow"; text: string; items: string[] | null }
  | Map<string, YamlNode>
  | YamlNode[];

const asMap = (node: YamlNode | undefined): Map<string, YamlNode> | null =>
  node instanceof Map ? node : null;

const asList = (node: YamlNode | undefined): YamlNode[] | null =>
  Array.isArray(node) ? node : null;

const asScalar = (node: YamlNode | undefined): string | null =>
  node && !Array.isArray(node) && !(node instanceof Map) && node.kind === "scalar" ? node.value : null;

const stringList = (node: YamlNode | undefined): string[] => {
  if (Array.isArray(node)) {
    return node.map((item) => asScalar(item)).filter((v): v is string => v !== null);
  }
  if (node && !(node instanceof Map) && node.kind === "flow" && node.items) {
    return node.items;
  }
  return [];
};

/**
 * Manifests intentionally excluded from CI vulnerability audits and Dependabot.
 * Every entry must still exist in git and carry a clear justification.
 */
export const EXCLUDED_MANIFESTS: Record<string, string> = {
  "src-tauri/crates/waylode-protocol/fuzz/Cargo.lock":
    "Isolated cargo-fuzz workspace (libfuzzer-sys); intentionally excluded from cargo-deny and release builds",
  "plugins/waylode/skills/merge-train/failset/go.mod":
    "Zero-dependency skill helper module with no external require directives",
};

function trackedManifests(): string[] {
  const out = execFileSync(
    "git",
    ["ls-files", "*bun.lock", "*Cargo.lock", "*go.mod"],
    { cwd: REPO, encoding: "utf8" },
  );
  return out
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.includes("node_modules/"))
    .sort();
}

function manifestDir(manifestPath: string): string {
  const dir = posix.dirname(manifestPath);
  return dir === "." ? "." : dir;
}

function dependabotDir(manifestPath: string): string {
  const dir = manifestDir(manifestPath);
  return dir === "." ? "/" : `/${dir}`;
}

function expectedEcosystem(manifestPath: string): "bun" | "cargo" | "gomod" {
  if (manifestPath.endsWith("bun.lock")) return "bun";
  if (manifestPath.endsWith("Cargo.lock")) return "cargo";
  if (manifestPath.endsWith("go.mod")) return "gomod";
  throw new Error(`Unsupported manifest path: ${manifestPath}`);
}

/**
 * Pure contract check over the manifest list, bun-audit.yml text, and
 * dependabot.yml text so self-tests can verify every failure mode.
 */
export function manifestCoverageProblems(
  manifests: string[],
  workflowYaml: string,
  dependabotYaml: string,
): string[] {
  const problems: string[] = [];
  const wf = asMap(parseWorkflowYaml(workflowYaml) as YamlNode);
  const dep = asMap(parseWorkflowYaml(dependabotYaml) as YamlNode);

  if (!wf) return ["bun-audit.yml did not parse as a YAML mapping"];
  if (!dep) return ["dependabot.yml did not parse as a YAML mapping"];

  const onNode = asMap(wf.get("on"));
  const pushPaths = new Set(stringList(asMap(onNode?.get("push"))?.get("paths")));
  const prPaths = new Set(stringList(asMap(onNode?.get("pull_request"))?.get("paths")));

  const jobs = asMap(wf.get("jobs"));
  const auditJob = asMap(jobs?.get("audit"));
  const auditStrategy = asMap(auditJob?.get("strategy"));
  const auditDirs = new Set(stringList(asMap(auditStrategy?.get("matrix"))?.get("dir")));
  if (asScalar(auditStrategy?.get("fail-fast")) !== "false") {
    problems.push("bun-audit.yml: jobs.audit.strategy.fail-fast must be false");
  }

  const cargoDenyJob = asMap(jobs?.get("cargo-deny"));
  const cargoDenyStrategy = asMap(cargoDenyJob?.get("strategy"));
  const cargoDenyManifests = new Set(stringList(asMap(cargoDenyStrategy?.get("matrix"))?.get("manifest")));
  if (asScalar(cargoDenyStrategy?.get("fail-fast")) !== "false") {
    problems.push("bun-audit.yml: jobs.cargo-deny.strategy.fail-fast must be false");
  }
  const cargoDenySteps = asList(cargoDenyJob?.get("steps")) ?? [];
  const hasSharedDenyConfig = cargoDenySteps.some((step) => {
    const withMap = asMap(asMap(step)?.get("with"));
    const args = asScalar(withMap?.get("arguments")) ?? "";
    return args.includes("--config src-tauri/deny.toml");
  });
  if (!hasSharedDenyConfig) {
    problems.push("bun-audit.yml: jobs.cargo-deny must pass --config src-tauri/deny.toml");
  }

  const govulncheckJob = asMap(jobs?.get("govulncheck"));
  const govulncheckSteps = asList(govulncheckJob?.get("steps")) ?? [];
  const govulncheckDirs = new Set<string>();
  for (const step of govulncheckSteps) {
    const stepMap = asMap(step);
    const run = asScalar(stepMap?.get("run")) ?? "";
    if (/\bgovulncheck\b/.test(run)) {
      govulncheckDirs.add(asScalar(stepMap?.get("working-directory")) ?? ".");
    }
  }

  // Parse dependabot.yml updates
  const updates = asList(dep.get("updates")) ?? [];
  const dependabotEntries = new Map<string, { interval: string | null; grouped: boolean }>();
  for (const entry of updates) {
    const map = asMap(entry);
    if (!map) continue;
    const eco = asScalar(map.get("package-ecosystem"));
    const dir = asScalar(map.get("directory"));
    const interval = asScalar(asMap(map.get("schedule"))?.get("interval"));
    const groups = asMap(map.get("groups"));
    const grouped = groups !== null && groups.size > 0;
    if (eco && dir) {
      dependabotEntries.set(`${eco}:${dir}`, { interval, grouped });
    }
  }

  if (!dependabotEntries.has("github-actions:/")) {
    problems.push("dependabot.yml: missing github-actions entry for /");
  }

  for (const manifest of manifests) {
    const dir = manifestDir(manifest);
    const depDir = dependabotDir(manifest);
    const eco = expectedEcosystem(manifest);

    // 1. Workflow path filters
    const requiredPaths =
      eco === "bun"
        ? [manifest, dir === "." ? "package.json" : `${dir}/package.json`]
        : eco === "cargo"
          ? [manifest, `${dir}/Cargo.toml`]
          : [manifest];

    for (const p of requiredPaths) {
      if (!pushPaths.has(p)) {
        problems.push(`bun-audit.yml: on.push.paths is missing "${p}" (for ${manifest})`);
      }
      if (!prPaths.has(p)) {
        problems.push(`bun-audit.yml: on.pull_request.paths is missing "${p}" (for ${manifest})`);
      }
    }

    // 2. Workflow audit job coverage
    if (eco === "bun" && !auditDirs.has(dir)) {
      problems.push(`bun-audit.yml: jobs.audit matrix is missing "${dir}" (for ${manifest})`);
    }
    if (eco === "cargo") {
      const cargoToml = `${dir}/Cargo.toml`;
      if (!cargoDenyManifests.has(cargoToml)) {
        problems.push(`bun-audit.yml: jobs.cargo-deny matrix is missing "${cargoToml}" (for ${manifest})`);
      }
    }
    if (eco === "gomod" && !govulncheckDirs.has(dir)) {
      problems.push(`bun-audit.yml: jobs.govulncheck does not audit "${dir}" (for ${manifest})`);
    }

    // 3. Dependabot coverage
    const depKey = `${eco}:${depDir}`;
    const depEntry = dependabotEntries.get(depKey);
    if (!depEntry) {
      problems.push(`dependabot.yml: missing ${eco} entry for "${depDir}" (for ${manifest})`);
    } else {
      if (depEntry.interval !== "weekly") {
        problems.push(`dependabot.yml: ${depKey} schedule.interval must be weekly (got ${depEntry.interval})`);
      }
      if (!depEntry.grouped) {
        problems.push(`dependabot.yml: ${depKey} must define at least one update group`);
      }
    }
  }

  return problems;
}

describe("first-party manifest coverage contract", () => {
  const allTracked = trackedManifests();
  const firstParty = allTracked.filter((m) => !(m in EXCLUDED_MANIFESTS));
  const workflow = read(".github/workflows/bun-audit.yml");
  const dependabot = read(".github/dependabot.yml");

  it("enumerates all nine expected first-party manifests and keeps exclusions valid", () => {
    expect(firstParty).toEqual([
      "apps/mobile/bun.lock",
      "bun.lock",
      "crates/waylode-gate-proxy/Cargo.lock",
      "crates/waylode-worktree/Cargo.lock",
      "go/go.mod",
      "packages/waylode-core/bun.lock",
      "src-tauri/Cargo.lock",
      "src-tauri/crates/waylode-protocol/Cargo.lock",
      "src-tauri/crates/waylode-vt/Cargo.lock",
    ]);

    for (const [excluded, reason] of Object.entries(EXCLUDED_MANIFESTS)) {
      expect(reason.length, `${excluded} has a documented reason`).toBeGreaterThan(15);
      expect(allTracked, `stale exclusion: ${excluded} is no longer tracked`).toContain(excluded);
      if (excluded.endsWith("go.mod")) {
        const content = read(excluded);
        expect(content, `${excluded} gained external dependencies; remove it from EXCLUDED_MANIFESTS`).not.toMatch(/^\s*require\b/m);
      }
    }
  });

  it("covers every tracked first-party manifest in bun-audit.yml and dependabot.yml", () => {
    expect(manifestCoverageProblems(firstParty, workflow, dependabot)).toEqual([]);
  });

  it("runs govulncheck with the gusset build tag and keeps sibling pins aligned with ci.yml", () => {
    const auditWf = asMap(parseWorkflowYaml(workflow) as YamlNode);
    const ciWf = asMap(parseWorkflowYaml(read(".github/workflows/ci.yml")) as YamlNode);
    const govulnJob = asMap(asMap(auditWf?.get("jobs"))?.get("govulncheck"));
    const gussetJob = asMap(asMap(ciWf?.get("jobs"))?.get("gusset"));

    const govulnEnv = asMap(govulnJob?.get("env"));
    const gussetEnv = asMap(gussetJob?.get("env"));
    expect(asScalar(govulnEnv?.get("DEVCOUNCIL_PIN"))).toBe(asScalar(gussetEnv?.get("DEVCOUNCIL_PIN")));
    expect(asScalar(govulnEnv?.get("GUSSET_PIN"))).toBe(asScalar(gussetEnv?.get("GUSSET_PIN")));

    const steps = asList(govulnJob?.get("steps")) ?? [];
    const hasGussetScan = steps.some((step) => {
      const run = asScalar(asMap(step)?.get("run")) ?? "";
      return run.includes("cgo-env.sh --export") && /\bgovulncheck\s+-tags\s+gusset\b/.test(run);
    });
    expect(hasGussetScan, "govulncheck job must run a gusset-tagged scan with cgo-env.sh --export").toBe(true);
  });

  describe("the rule fails when a new manifest is missing from CI or Dependabot", () => {
    it("reports a missing bun.lock from both bun-audit.yml and dependabot.yml", () => {
      const problems = manifestCoverageProblems([...firstParty, "packages/new-pkg/bun.lock"], workflow, dependabot);
      const joined = problems.join("\n");
      expect(joined).toContain('on.push.paths is missing "packages/new-pkg/bun.lock"');
      expect(joined).toContain('jobs.audit matrix is missing "packages/new-pkg"');
      expect(joined).toContain('dependabot.yml: missing bun entry for "/packages/new-pkg"');
    });

    it("reports a missing Cargo.lock from both bun-audit.yml and dependabot.yml", () => {
      const problems = manifestCoverageProblems([...firstParty, "crates/new-crate/Cargo.lock"], workflow, dependabot);
      const joined = problems.join("\n");
      expect(joined).toContain('on.pull_request.paths is missing "crates/new-crate/Cargo.toml"');
      expect(joined).toContain('jobs.cargo-deny matrix is missing "crates/new-crate/Cargo.toml"');
      expect(joined).toContain('dependabot.yml: missing cargo entry for "/crates/new-crate"');
    });

    it("reports a missing go.mod from both bun-audit.yml and dependabot.yml", () => {
      const problems = manifestCoverageProblems([...firstParty, "tools/new-go/go.mod"], workflow, dependabot);
      const joined = problems.join("\n");
      expect(joined).toContain('jobs.govulncheck does not audit "tools/new-go"');
      expect(joined).toContain('dependabot.yml: missing gomod entry for "/tools/new-go"');
    });
  });
});
