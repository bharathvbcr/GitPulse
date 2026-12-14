import { execFile } from "node:child_process";
import { mkdtemp, mkdir, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vitest";

const execFileAsync = promisify(execFile);
const scriptPath = fileURLToPath(new URL("./bench-dedicated-macos.sh", import.meta.url));
const workflowPath = fileURLToPath(new URL("../.github/workflows/benches.yml", import.meta.url));
const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

async function runScript(env: Record<string, string>) {
  try {
    const { stdout, stderr } = await execFileAsync("bash", [scriptPath], {
      env: { ...process.env, ...env },
    });
    return { code: 0, stdout, stderr };
  } catch (error) {
    const e = error as { code: number; stdout: string; stderr: string };
    return { code: e.code ?? 1, stdout: e.stdout ?? "", stderr: e.stderr ?? "" };
  }
}

describe("bench-dedicated-macos.sh quiet-runner guards", () => {
  it("fails closed when host load is >= 0.25 * cpu_count", async () => {
    const res = await runScript({
      GITPULSE_BENCH_CPU_COUNT_OVERRIDE: "16",
      GITPULSE_BENCH_LOAD1_OVERRIDE: "4.00",
      GITPULSE_BENCH_SKIP_PROC_CHECK: "1",
      GITPULSE_BENCH_DRY_RUN: "1",
    });
    expect(res.code).toBe(1);
    expect(res.stderr).toMatch(/host is too noisy.*load1=4\.00 on 16 CPUs/);
  });

  it("fails closed when concurrent background builds are detected", async () => {
    const res = await runScript({
      GITPULSE_BENCH_CPU_COUNT_OVERRIDE: "16",
      GITPULSE_BENCH_LOAD1_OVERRIDE: "1.20",
      GITPULSE_BENCH_PROCS_OVERRIDE: "12345 /usr/local/bin/cargo build --release",
      GITPULSE_BENCH_DRY_RUN: "1",
    });
    expect(res.code).toBe(1);
    expect(res.stderr).toMatch(/concurrent background build processes detected/);
  });

  it("passes quiet-host and repo checks in dry-run mode when load < 0.25 * cpu_count", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "bench-dedicated-"));
    tempDirs.push(dir);
    const repo = path.join(dir, "repo");
    await mkdir(path.join(repo, ".git"), { recursive: true });

    const res = await runScript({
      GITPULSE_BENCH_CPU_COUNT_OVERRIDE: "16",
      GITPULSE_BENCH_LOAD1_OVERRIDE: "2.50",
      GITPULSE_BENCH_PROCS_OVERRIDE: "",
      GITPULSE_BENCH_SKIP_PROC_CHECK: "1",
      GITPULSE_BENCH_REPO: repo,
      GITPULSE_BENCH_JSON_DIR: path.join(dir, "out"),
      GITPULSE_BENCH_DRY_RUN: "1",
    });
    expect(res.code).toBe(0);
    expect(res.stdout).toMatch(/quiet host check passed/);
    expect(res.stdout).toMatch(/dry-run complete/);
  });

  it("benches.yml locks dedicated-macos-replay to schedule/workflow_dispatch, contents: read, offline Cargo, and concurrency 1", async () => {
    const yml = await readFile(workflowPath, "utf8");
    expect(yml).not.toMatch(/^\s*pull_request\s*:/m);
    expect(yml).toMatch(/^permissions:\s*\n\s+contents:\s*read/m);
    expect(yml).toContain("worktree_create");
    expect(yml).toContain("CARGO_NET_OFFLINE: \"true\"");
    expect(yml).toContain("waylode-bench-quiet");
    expect(yml).toContain("group: waylode-bench-dedicated-macos");
    expect(yml).toContain("cancel-in-progress: false");
  });
});
