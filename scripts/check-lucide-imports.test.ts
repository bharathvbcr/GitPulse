import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  DEPRECATED_LUCIDE_ALIASES,
  checkLucideImports,
  scanSourceForDeprecatedLucideImports,
} from "./check-lucide-imports.mjs";

const SCRIPT_PATH = fileURLToPath(new URL("./check-lucide-imports.mjs", import.meta.url));
const tempDirs: string[] = [];

function makeTempDir(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "check-lucide-imports-"));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("check-lucide-imports", () => {
  it("passes on the live src/ tree with zero deprecated aliases", () => {
    const result = checkLucideImports();
    expect(result.filesChecked).toBeGreaterThan(50);
    expect(result.violations).toEqual([]);
  });

  it("detects single-line, multi-line, aliased, commented, and type imports", () => {
    const source = [
      "<script lang=\"ts\">",
      "  import { Check, AlertCircle } from \"@lucide/svelte\";",
      "  import {",
      "    // legacy warning icon",
      "    AlertTriangle as WarnIcon,",
      "    /* spinner */ Loader2,",
      "    CircleAlert,",
      "  } from '@lucide/svelte';",
      "  import type { GitCommit } from \"@lucide/svelte\";",
      "  type InlineRef = typeof import(\"@lucide/svelte\").CheckCircle2;",
      "</script>",
    ].join("\n");

    const violations = scanSourceForDeprecatedLucideImports(source, "Demo.svelte");
    expect(violations).toEqual([
      { file: "Demo.svelte", line: 2, alias: "AlertCircle", canonical: "CircleAlert" },
      { file: "Demo.svelte", line: 5, alias: "AlertTriangle", canonical: "TriangleAlert" },
      { file: "Demo.svelte", line: 6, alias: "Loader2", canonical: "LoaderCircle" },
      { file: "Demo.svelte", line: 9, alias: "GitCommit", canonical: "GitCommitHorizontal" },
      { file: "Demo.svelte", line: 10, alias: "CheckCircle2", canonical: "CircleCheck" },
    ]);
  });

  it("allows canonical icon names and non-lucide imports of the same identifier", () => {
    const source = [
      "import { CircleAlert, TriangleAlert, CircleCheck, ShieldQuestionMark, Funnel } from \"@lucide/svelte\";",
      "import { Filter, Columns } from \"./local-helpers\";",
    ].join("\n");

    expect(scanSourceForDeprecatedLucideImports(source, "Clean.ts")).toEqual([]);
  });

  it("exits non-zero via CLI when a deprecated alias is introduced", () => {
    const dir = makeTempDir();
    writeFileSync(
      path.join(dir, "Bad.svelte"),
      `<script lang="ts">\n  import { DownloadCloud as FetchIcon } from "@lucide/svelte";\n</script>\n<FetchIcon />\n`,
      "utf8",
    );

    const run = spawnSync(process.execPath, [SCRIPT_PATH, "--src", dir], { encoding: "utf8" });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("Bad.svelte:2");
    expect(run.stderr).toContain("DownloadCloud -> use CloudDownload");
  });

  it("exits 0 via CLI on --help and on a clean directory", () => {
    const help = spawnSync(process.execPath, [SCRIPT_PATH, "--help"], { encoding: "utf8" });
    expect(help.status).toBe(0);
    expect(help.stdout).toContain("Usage:");

    const dir = makeTempDir();
    writeFileSync(
      path.join(dir, "Good.svelte"),
      `<script lang="ts">\n  import { CloudDownload, CircleAlert } from "@lucide/svelte";\n</script>\n`,
      "utf8",
    );
    const clean = spawnSync(process.execPath, [SCRIPT_PATH, "--src", dir], { encoding: "utf8" });
    expect(clean.status).toBe(0);
    expect(clean.stdout).toContain("0 deprecated aliases");
  });

  it("covers all 19 deprecated aliases", () => {
    expect(Object.keys(DEPRECATED_LUCIDE_ALIASES)).toHaveLength(19);
  });
});
