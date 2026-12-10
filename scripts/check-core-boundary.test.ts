import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { checkCoreBoundary } from "./check-core-boundary.mjs";

const tempDirs: string[] = [];

function makeSandbox(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "core-boundary-"));
  tempDirs.push(dir);
  mkdirSync(path.join(dir, "packages", "waylode-core", "src"), { recursive: true });
  mkdirSync(path.join(dir, "src", "lib"), { recursive: true });
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("checkCoreBoundary", () => {
  it("passes on the real repository", () => {
    expect(checkCoreBoundary()).toEqual([]);
  });

  it("rejects Svelte, Tauri, and DOM imports or globals in packages/waylode-core/src", () => {
    const root = makeSandbox();
    writeFileSync(
      path.join(root, "packages", "waylode-core", "src", "badSvelte.ts"),
      `import { writable } from "svelte/store";\nexport const x = writable(0);\n`,
    );
    writeFileSync(
      path.join(root, "packages", "waylode-core", "src", "badTauri.ts"),
      `import { invoke } from "@tauri-apps/api/core";\nexport const run = () => invoke("ping");\n`,
    );
    writeFileSync(
      path.join(root, "packages", "waylode-core", "src", "badDom.ts"),
      `export const title = () => document.title;\n`,
    );

    const violations = checkCoreBoundary(root);
    expect(violations).toEqual(
      expect.arrayContaining([
        expect.stringContaining("badSvelte.ts: forbidden Svelte import"),
        expect.stringContaining("badTauri.ts: forbidden Tauri import"),
        expect.stringContaining("badDom.ts: forbidden DOM global reference (document)"),
      ]),
    );
  });

  it("ignores DOM words inside comments and string literals", () => {
    const root = makeSandbox();
    writeFileSync(
      path.join(root, "packages", "waylode-core", "src", "clean.ts"),
      `// A process this window started.\nexport const msg = "document window navigator";\n`,
    );
    expect(checkCoreBoundary(root)).toEqual([]);
  });

  it("rejects duplicate wordDiff.ts, plane.ts, and local helper re-implementations in src/lib", () => {
    const root = makeSandbox();
    mkdirSync(path.join(root, "src", "lib", "diff"), { recursive: true });
    mkdirSync(path.join(root, "src", "lib", "agents"), { recursive: true });
    mkdirSync(path.join(root, "src", "lib", "repos"), { recursive: true });
    writeFileSync(path.join(root, "src", "lib", "diff", "wordDiff.ts"), "export const x = 1;\n");
    writeFileSync(path.join(root, "src", "lib", "agents", "plane.ts"), "export const y = 2;\n");
    writeFileSync(
      path.join(root, "src", "lib", "repos", "paths.ts"),
      "export function normalizeRepoPath(raw: string) { return raw; }\n",
    );

    const violations = checkCoreBoundary(root);
    expect(violations).toEqual(
      expect.arrayContaining([
        expect.stringContaining("src/lib/diff/wordDiff.ts: duplicate desktop implementation"),
        expect.stringContaining("src/lib/agents/plane.ts: duplicate desktop implementation"),
        expect.stringContaining("src/lib/repos/paths.ts: duplicates normalizeRepoPath"),
      ]),
    );
  });
});
