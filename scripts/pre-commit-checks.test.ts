import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { INSTALL_HINT as ACTIONLINT_INSTALL_HINT } from "./check-workflows.mjs";
import { main, runPreCommitChecks, selectGates } from "./pre-commit-checks.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const HOOKS_DIR = join(REPO_ROOT, ".githooks");

const hasBash = (() => {
  try {
    execFileSync("bash", ["-c", "exit 0"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();

const gitAvailable = (() => {
  try {
    execFileSync("git", ["--version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();

const dirs: string[] = [];

afterEach(() => {
  for (const dir of dirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

function envWithoutIdentity(): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env };
  for (const key of ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]) {
    delete env[key];
  }
  return env;
}

describe("selectGates", () => {
  it("skips all gates for unrelated documentation files", () => {
    expect(selectGates(["README.md", "docs/INSTALLATION.md", "CHANGELOG.md"])).toEqual([]);
  });

  it("maps frontend TypeScript, Svelte, CSS, and config files to check and design:gate", () => {
    const svelteGates = selectGates(["src/App.svelte"]);
    expect(svelteGates.map((g) => g.id)).toEqual(["frontend-check", "design-gate"]);

    const cssGates = selectGates(["src/styles/app.css"]);
    expect(cssGates.map((g) => g.id)).toEqual(["frontend-check", "design-gate"]);

    const configGates = selectGates(["tsconfig.node.json", "svelte.config.js"]);
    expect(configGates.map((g) => g.id)).toEqual(["frontend-check"]);
  });

  it("maps src/lib/** and src-tauri/src/** to IPC and type contract checks", () => {
    const libGates = selectGates(["src/lib/ipc/client.ts"]);
    expect(libGates.map((g) => g.id)).toEqual(["frontend-check", "design-gate", "ipc-contract", "coverage-types"]);

    const rustSrcGates = selectGates(["src-tauri/src/commands.rs"]);
    expect(rustSrcGates.map((g) => g.id)).toEqual(["cargo-fmt", "ipc-contract", "coverage-types"]);

    const scriptGates = selectGates(["scripts/check-ipc-contract.mjs"]);
    expect(scriptGates.map((g) => g.id)).toEqual(["ipc-contract", "coverage-types"]);
  });

  it("maps each Rust crate to its own cargo fmt manifest without double-matching waylode-vt", () => {
    const vtOnly = selectGates(["src-tauri/crates/waylode-vt/src/lib.rs"]);
    expect(vtOnly.map((g) => g.id)).toEqual(["vt-fmt"]);
    expect(vtOnly[0].args).toEqual(["fmt", "--manifest-path", "src-tauri/crates/waylode-vt/Cargo.toml", "--all", "--", "--check"]);

    const worktree = selectGates(["crates/waylode-worktree/src/lib.rs"]);
    expect(worktree.map((g) => g.id)).toEqual(["worktree-fmt"]);

    const gateProxy = selectGates(["crates/waylode-gate-proxy/src/main.rs"]);
    expect(gateProxy.map((g) => g.id)).toEqual(["gate-proxy-fmt"]);

    const allCrates = selectGates([
      "src-tauri/src/main.rs",
      "src-tauri/crates/waylode-vt/src/lib.rs",
      "crates/waylode-worktree/src/lib.rs",
      "crates/waylode-gate-proxy/src/lib.rs",
    ]);
    expect(allCrates.map((g) => g.id)).toEqual([
      "vt-fmt",
      "cargo-fmt",
      "worktree-fmt",
      "gate-proxy-fmt",
      "ipc-contract",
      "coverage-types",
    ]);
  });

  it("maps workflow files and check-workflows.mjs to check:workflows", () => {
    expect(selectGates([".github/workflows/ci.yml"]).map((g) => g.id)).toEqual(["workflow-lint"]);
    expect(selectGates([".github/workflows/custom.yaml"]).map((g) => g.id)).toEqual(["workflow-lint"]);
    expect(selectGates(["scripts/check-workflows.mjs"]).map((g) => g.id)).toEqual(["workflow-lint"]);
  });

  it("maps version manifest files and plugins/** to check:release", () => {
    expect(selectGates(["package.json"]).map((g) => g.id)).toEqual(["frontend-check", "release-version"]);
    expect(selectGates(["src-tauri/Cargo.toml"]).map((g) => g.id)).toEqual(["release-version"]);
    expect(selectGates(["src-tauri/tauri.conf.json"]).map((g) => g.id)).toEqual(["release-version"]);
    expect(selectGates(["crates/waylode-worktree/Cargo.toml"]).map((g) => g.id)).toEqual(["release-version"]);
    expect(selectGates(["plugins/waylode/plugin.json"]).map((g) => g.id)).toEqual(["release-version"]);
  });

  it("normalizes Windows backslash paths", () => {
    const gates = selectGates([".github\\workflows\\ci.yml", "src\\App.svelte"]);
    expect(gates.map((g) => g.id)).toEqual(["frontend-check", "design-gate", "workflow-lint"]);
  });
});

describe("runPreCommitChecks", () => {
  it("runs all matched gates without short-circuiting and reports every failure", () => {
    const executed: string[] = [];
    const errors: string[] = [];
    const result = runPreCommitChecks({
      stagedFiles: ["src/App.svelte", ".github/workflows/ci.yml"],
      runGate: (program, args) => {
        const cmd = [program, ...args].join(" ");
        executed.push(cmd);
        if (cmd === "bun run check") return { status: 1 };
        if (cmd === "bun run design:gate") return { status: 0 };
        if (cmd === "bun run check:workflows") return { status: 1 };
        return { status: 0 };
      },
      log: () => {},
      error: (msg) => errors.push(msg),
    });

    expect(result.code).toBe(1);
    expect(executed).toEqual(["bun run check", "bun run design:gate", "bun run check:workflows"]);
    const summary = errors.join("\n");
    expect(summary).toContain("2 of 3 check(s) failed");
    expect(summary).toContain("Fix / re-run: bun run check");
    expect(summary).toContain("Fix / re-run: bun run check:workflows");
    expect(summary).toContain("--no-verify");
  });

  it("fails and prints the actionlint install hint when check:workflows exits 2", () => {
    const errors: string[] = [];
    const result = runPreCommitChecks({
      stagedFiles: [".github/workflows/ci.yml"],
      runGate: () => ({ status: 2 }),
      log: () => {},
      error: (msg) => errors.push(msg),
    });

    expect(result.code).toBe(1);
    const summary = errors.join("\n");
    expect(summary).toContain("exit 2");
    expect(summary).toContain(ACTIONLINT_INSTALL_HINT);
  });

  it("returns 0 without invoking any gate when no staged files match", () => {
    let calls = 0;
    const result = runPreCommitChecks({
      stagedFiles: ["docs/README.md"],
      runGate: () => {
        calls += 1;
        return { status: 0 };
      },
      log: () => {},
      error: () => {},
    });

    expect(result.code).toBe(0);
    expect(calls).toBe(0);
  });

  it("answers --help with usage and exit 0", () => {
    const logged: string[] = [];
    const original = console.log;
    console.log = (...args: unknown[]) => void logged.push(args.join(" "));
    try {
      expect(main(["--help"])).toBe(0);
      expect(logged.join("\n")).toContain("Usage:");
    } finally {
      console.log = original;
    }
  });
});

describe.skipIf(!gitAvailable || !hasBash)(".githooks/pre-commit delegation", { timeout: 30_000 }, () => {
  it("delegates to scripts/pre-commit-checks.mjs when present and propagates non-zero exit", () => {
    const dir = mkdtempSync(join(tmpdir(), "gitpulse-precommit-delegate-"));
    dirs.push(dir);
    const env = envWithoutIdentity();

    execFileSync("git", ["init", "-q", "-b", "main"], { cwd: dir, env });
    execFileSync("git", ["config", "core.hooksPath", HOOKS_DIR], { cwd: dir, env });
    execFileSync("git", ["config", "commit.gpgsign", "false"], { cwd: dir, env });
    execFileSync("git", ["config", "user.name", "Ada"], { cwd: dir, env });
    execFileSync("git", ["config", "user.email", "ada@gitpulse.dev"], { cwd: dir, env });

    mkdirSync(join(dir, "scripts"), { recursive: true });
    writeFileSync(
      join(dir, "scripts", "pre-commit-checks.mjs"),
      'console.error("stub-pre-commit: failed check"); process.exit(1);\n',
    );
    writeFileSync(join(dir, "note.md"), "hello\n");
    execFileSync("git", ["add", "note.md"], { cwd: dir, env });

    let failed = false;
    let stderr = "";
    try {
      execFileSync("git", ["commit", "-m", "test"], { cwd: dir, env, encoding: "utf8" });
    } catch (error) {
      failed = true;
      stderr = error instanceof Error && "stderr" in error ? String((error as { stderr?: unknown }).stderr ?? "") : "";
    }

    expect(failed).toBe(true);
    expect(stderr).toContain("stub-pre-commit: failed check");
  });
});
