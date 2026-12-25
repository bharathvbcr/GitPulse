// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, globSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");

/**
 * Icons are imported one module each (`@lucide/svelte/icons/<name>`), never
 * from the package barrel. The production bundle tree-shakes either way, but
 * everything that does not (vitest, the dev server's dependency pass, the
 * build's module graph) loaded all ~1,700 icon components for any file that
 * named one: 5,970 modules transformed per build against 1,809 now, and a
 * five-file component test sample went from 8.4 s to under 4 s.
 * A type-only reference (`import type`, `typeof import(...)`) loads nothing
 * and stays allowed.
 */
describe("lucide icon imports", () => {
  const files = globSync("{src,harness}/**/*.{ts,svelte}", { cwd: repoRoot })
    .map((file) => file.split("\\").join("/"))
    .filter((file) => !/\.test\.ts$/.test(file));

  it("never load the icon barrel at runtime", () => {
    expect(files.length, "the walk found the source tree").toBeGreaterThan(100);
    const barrel = /^\s*import\s+(?!type\b)[^;]*?from\s*["']@lucide\/svelte["']/m;
    const offenders = files.filter((file) => barrel.test(readFileSync(join(repoRoot, file), "utf8")));
    expect(offenders, 'import each icon from "@lucide/svelte/icons/<name>"').toEqual([]);
  });

  it("name icon modules that exist", () => {
    const deep = /from\s*["']@lucide\/svelte\/icons\/([\w-]+)["']/g;
    const missing = new Set<string>();
    for (const file of files) {
      for (const [, name] of readFileSync(join(repoRoot, file), "utf8").matchAll(deep)) {
        if (!existsSync(join(repoRoot, "node_modules/@lucide/svelte/dist/icons", `${name}.js`))) {
          missing.add(`${file}: ${name}`);
        }
      }
    }
    expect([...missing]).toEqual([]);
  });
});
