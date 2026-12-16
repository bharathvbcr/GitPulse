import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

const ROOT = path.resolve(import.meta.dirname, "..");

function read(rel: string): string {
  return readFileSync(path.join(ROOT, rel), "utf8");
}

describe("performance claims contract", () => {
  it("registers merge_train and governor_load in Cargo.toml, benches/, and benches.yml", () => {
    const cargoToml = read("src-tauri/Cargo.toml");
    const benchesYml = read(".github/workflows/benches.yml");
    const benchesLine = benchesYml
      .split("\n")
      .find((line) => line.trim().startsWith("BENCHES:"));

    expect(benchesLine).toBeTruthy();

    for (const bench of ["merge_train", "governor_load"]) {
      expect(existsSync(path.join(ROOT, "src-tauri/benches", `${bench}.rs`))).toBe(true);
      expect(cargoToml).toMatch(new RegExp(`\\[\\[bench\\]\\]\\s*\\nname\\s*=\\s*"${bench}"`));
      expect(benchesLine).toContain(bench);
    }
  });

  it("commits valid schema-1 baselines for ubuntu-latest and macos-latest", () => {
    for (const runner of ["ubuntu-latest", "macos-latest"]) {
      const rel = `src-tauri/benches/baselines/${runner}.json`;
      expect(existsSync(path.join(ROOT, rel)), `missing ${rel}`).toBe(true);
      const parsed = JSON.parse(read(rel));
      expect(parsed.schema).toBe(1);
      expect(parsed.runner_class).toBe(runner);
      expect(typeof parsed.benches).toBe("object");
      expect(parsed.benches.merge_train).toBeTruthy();
      expect(parsed.benches.governor_load).toBeTruthy();
    }
  });

  it("ships cow-benchmarks.yml and a schema-1 cow-cache-benchmark.json manifest", () => {
    expect(existsSync(path.join(ROOT, ".github/workflows/cow-benchmarks.yml"))).toBe(true);
    expect(existsSync(path.join(ROOT, "scripts/cow-benchmark.mjs"))).toBe(true);

    const manifestPath = path.join(ROOT, "docs/benchmarks/cow-cache-benchmark.json");
    expect(existsSync(manifestPath)).toBe(true);
    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    expect(manifest.schema_version).toBe(1);
    const ids = (manifest.filesystems ?? []).map((entry: { id: string }) => entry.id);
    expect(ids).toEqual(["apfs", "btrfs", "xfs", "refs", "ext4", "ntfs"]);
  });

  it("does not retain stale 100k timings or contradicted idle-timer claims in docs", () => {
    const readme = read("README.md");
    const whyWaylode = read("docs/WHY_WAYLODE.md");
    const releaseNotes = read("docs/RELEASE_NOTES_v0.2.0.md");

    expect(readme).not.toContain("~41 ms");
    expect(readme).not.toContain("about 41 ms");
    expect(readme).not.toContain("about 58 ms");
    expect(readme).not.toContain("Background windows stop their timers instead of polling.");
    expect(readme).toContain("IDLE_AUTO_AGENTS_TICK");

    expect(whyWaylode).not.toContain("~41 ms");
    expect(whyWaylode).not.toContain("~58 ms");

    expect(releaseNotes).toContain("clean anchor at the same `HEAD`");
    expect(releaseNotes).toContain("VACUUM INTO");
    expect(releaseNotes).not.toContain("GPU terminal benchmark pending");
  });
});
