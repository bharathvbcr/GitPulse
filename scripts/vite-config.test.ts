// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  appendHarnessCssSource,
  evaluateBundleBudget,
  gitpulseBundleBudget,
  gitpulseHarnessCssSource,
  gitpulseManualChunk,
  gitpulseTauriFullReload,
  MAX_EAGER_CSS_BYTES,
  MAX_EAGER_JS_BYTES,
  MAX_PRODUCTION_CHUNK_BYTES,
  tauriHotUpdateDecision,
} from "../vite.config.ts";
import vitestConfig from "../vitest.config.ts";

const tsconfig = JSON.parse(
  readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "tsconfig.json"), "utf8"),
) as { compilerOptions?: { types?: string[] }; include?: string[] };

describe("gitpulseManualChunk", () => {
  it("isolates the large runtimes from the application entry", () => {
    expect(gitpulseManualChunk("/repo/node_modules/@xterm/xterm/lib/xterm.js")).toBe(
      "vendor-xterm",
    );
    // Deliberately unclaimed: a named chunk would hoist EVERY glyph into one
    // startup chunk, including the 120 that only lazily-loaded views import.
    // Rollup places each icon with its importers instead.
    expect(
      gitpulseManualChunk("/repo/node_modules/@lucide/svelte/dist/icons/bug.js"),
    ).toBeUndefined();
    expect(gitpulseManualChunk("/repo/node_modules/svelte/src/internal/client/index.js")).toBe(
      "vendor-svelte",
    );
    expect(gitpulseManualChunk("/repo/node_modules/@tauri-apps/api/core.js")).toBe(
      "vendor-tauri",
    );
  });

  it("is cross-platform and leaves application modules in the entry graph", () => {
    // Not with the addons every terminal loads.
    expect(gitpulseManualChunk("/repo/node_modules/@xterm/addon-ligatures/lib/addon-ligatures.mjs")).toBe("vendor-xterm-ligatures");
    expect(gitpulseManualChunk("C:\\repo\\node_modules\\@xterm\\addon-webgl\\lib.js")).toBe(
      "vendor-xterm-addons",
    );
    expect(gitpulseManualChunk("C:\\repo\\node_modules\\@xterm\\xterm\\lib\\xterm.js")).toBe(
      "vendor-xterm",
    );
    expect(gitpulseManualChunk("/repo/src/lib/components/CoverageViewer.svelte")).toBeUndefined();
    expect(gitpulseManualChunk("/repo/node_modules/tiny-package/index.js")).toBe("vendor");
  });
});

describe("tauriHotUpdateDecision", () => {
  it("leaves browser HMR alone when Tauri env vars are absent", () => {
    expect(tauriHotUpdateDecision({}, "client")).toEqual({
      reloadClient: false,
      modules: undefined,
    });
    expect(tauriHotUpdateDecision({}, "ssr")).toEqual({
      reloadClient: false,
      modules: undefined,
    });
  });

  it("suppresses ESM HMR under Tauri and reloads only the client environment", () => {
    const env = { TAURI_ENV_PLATFORM: "darwin" };
    expect(tauriHotUpdateDecision(env, "client")).toEqual({
      reloadClient: true,
      modules: [],
    });
    expect(tauriHotUpdateDecision(env, "ssr")).toEqual({
      reloadClient: false,
      modules: [],
    });
  });
});

describe("gitpulseTauriFullReload", () => {
  it("registers a pre-order hotUpdate hook so Svelte cannot HMR first", () => {
    const plugin = gitpulseTauriFullReload({ TAURI_ENV_PLATFORM: "darwin" });
    expect(plugin.name).toBe("gitpulse-tauri-full-reload");
    expect(plugin.hotUpdate).toMatchObject({ order: "pre" });
    expect(plugin.handleHotUpdate).toBeUndefined();
  });
});

describe("TypeScript 6 ambient types", () => {
  it("names node and vite/client so svelte-check can see process, node:*, and CSS", () => {
    // TS 6 defaults `types` to [] and stops auto-including @types/*. Without
    // this list, `bun run check` reports 250 missing-name errors that tests
    // never see, because Vitest loads Node types through its own pipeline.
    expect(tsconfig.compilerOptions?.types).toEqual(["node", "vite/client"]);
  });

  it("typechecks the harness pages, not only src", () => {
    // The harnesses ARE the real-UI verification layer, and they were outside
    // `include`, so svelte-check could not see them at all. A harness host
    // left referencing `$repoStore` with no import typechecked clean and then
    // failed as a Vite compile error sixty seconds into a browser run — the
    // only signal being a timeout naming the file.
    //
    // Note for anyone editing tsconfig.json: it is read with JSON.parse right
    // above, so it must stay comment-free. This guard is where the reason
    // lives.
    expect(tsconfig.include).toContain("harness/**/*.svelte");
    expect(tsconfig.include).toContain("harness/**/*.ts");
  });
});

describe("Vitest worker budget", () => {
  it("keeps coverage stress tests below the measured safe file concurrency", () => {
    const config = vitestConfig as { test?: { maxWorkers?: number } };
    expect(config.test?.maxWorkers).toBe(4);
  });
});

describe("gitpulseBundleBudget", () => {
  const chunk = (
    fileName: string,
    bytes: number,
    opts: { name?: string; isEntry?: boolean; imports?: string[]; importedCss?: string[] } = {},
  ) => ({
    type: "chunk" as const,
    fileName,
    name: opts.name ?? fileName,
    isEntry: opts.isEntry ?? false,
    code: "x".repeat(bytes),
    imports: opts.imports ?? [],
    viteMetadata: { importedCss: new Set(opts.importedCss ?? []) },
  });

  const cssAsset = (fileName: string, bytes: number) => ({
    type: "asset" as const,
    fileName,
    source: "a".repeat(bytes),
  });

  it("keeps the 640 KB per-chunk ceiling and sets eager JS/CSS ceilings below baseline", () => {
    expect(MAX_PRODUCTION_CHUNK_BYTES).toBe(640_000);
    expect(MAX_EAGER_JS_BYTES).toBeLessThan(1_556_581);
    expect(MAX_EAGER_CSS_BYTES).toBeLessThan(199_300);

    const plugin = gitpulseBundleBudget();
    expect(plugin.name).toBe("gitpulse-bundle-budget");
    expect(plugin.apply).toBe("build");
    expect(plugin.enforce).toBe("post");
  });

  it("reports and passes when per-chunk, eager JS, and eager CSS are within budget", () => {
    const bundle = {
      "assets/main.js": chunk("assets/main.js", 300_000, {
        name: "main",
        isEntry: true,
        imports: ["assets/shared.js"],
        importedCss: ["assets/main.css"],
      }),
      "assets/shared.js": chunk("assets/shared.js", 200_000, {
        importedCss: ["assets/app.css"],
      }),
      "assets/lazy.js": chunk("assets/lazy.js", 500_000, {
        importedCss: ["assets/lazy.css"],
      }),
      "assets/main.css": cssAsset("assets/main.css", 2_000),
      "assets/app.css": cssAsset("assets/app.css", 100_000),
      "assets/lazy.css": cssAsset("assets/lazy.css", 200_000),
    };
    const report = evaluateBundleBudget(bundle, {
      maxChunkBytes: 640_000,
      maxEagerJsBytes: 600_000,
      maxEagerCssBytes: 120_000,
    });
    expect(report.violations).toEqual([]);
    expect(report.eagerJsBytes).toBe(500_000);
    expect(report.eagerJsChunks).toBe(2);
    expect(report.eagerCssBytes).toBe(102_000);
    expect(report.eagerCssFiles).toBe(2);
  });

  it("flags per-chunk, eager JS, and eager CSS violations independently", () => {
    const bundle = {
      "assets/main.js": chunk("assets/main.js", 650_000, {
        name: "main",
        isEntry: true,
        imports: ["assets/shared.js"],
        importedCss: ["assets/main.css"],
      }),
      "assets/shared.js": chunk("assets/shared.js", 500_000),
      "assets/main.css": cssAsset("assets/main.css", 180_000),
    };
    const report = evaluateBundleBudget(bundle, {
      maxChunkBytes: 640_000,
      maxEagerJsBytes: 1_000_000,
      maxEagerCssBytes: 150_000,
    });
    expect(report.violations.some((v) => v.includes("assets/main.js"))).toBe(true);
    expect(report.violations.some((v) => v.includes("eager JS"))).toBe(true);
    expect(report.violations.some((v) => v.includes("eager CSS"))).toBe(true);
  });

  it("enforces MAX_PRODUCTION_CHUNK_BYTES, MAX_EAGER_JS_BYTES, and MAX_EAGER_CSS_BYTES in generateBundle", () => {
    const plugin = gitpulseBundleBudget();
    const hook = plugin.generateBundle;
    const runHook = typeof hook === "function" ? hook : hook?.handler;
    expect(typeof runHook).toBe("function");

    const okCtx = { info: vi.fn(), error: vi.fn() };
    runHook!.call(
      okCtx as never,
      {} as never,
      {
        "assets/main.js": chunk("assets/main.js", 300_000, {
          name: "main",
          isEntry: true,
          importedCss: ["assets/app.css"],
        }),
        "assets/app.css": cssAsset("assets/app.css", 100_000),
      } as never,
      false,
    );
    expect(okCtx.info).toHaveBeenCalledTimes(1);
    expect(okCtx.error).not.toHaveBeenCalled();

    const failCtx = { info: vi.fn(), error: vi.fn() };
    runHook!.call(
      failCtx as never,
      {} as never,
      {
        "assets/main.js": chunk("assets/main.js", MAX_PRODUCTION_CHUNK_BYTES + 1, {
          name: "main",
          isEntry: true,
          imports: ["assets/shared.js"],
          importedCss: ["assets/app.css"],
        }),
        "assets/shared.js": chunk("assets/shared.js", MAX_EAGER_JS_BYTES, {}),
        "assets/app.css": cssAsset("assets/app.css", MAX_EAGER_CSS_BYTES + 1),
      } as never,
      false,
    );
    expect(failCtx.error).toHaveBeenCalledTimes(1);
    const errorMsg = String(failCtx.error.mock.calls[0]?.[0] ?? "");
    expect(errorMsg).toContain(String(MAX_PRODUCTION_CHUNK_BYTES));
    expect(errorMsg).toContain(String(MAX_EAGER_JS_BYTES));
    expect(errorMsg).toContain(String(MAX_EAGER_CSS_BYTES));
  });
});

describe("gitpulseHarnessCssSource", () => {
  const sampleAppCss = [
    '@import "tailwindcss" source(none);',
    '@source "./";',
    '@source "../index.html";',
    "",
    "@theme {}",
  ].join("\n");

  it("registers as a serve-only pre-order Vite plugin", () => {
    const plugin = gitpulseHarnessCssSource();
    expect(plugin.name).toBe("gitpulse-harness-css-source");
    expect(plugin.apply).toBe("serve");
    expect(plugin.enforce).toBe("pre");
  });

  it('appends @source "../harness" to src/app.css across Unix, Windows, and query-string ids', () => {
    for (const id of [
      "/repo/src/app.css",
      "/repo/src/app.css?direct",
      "C:\\repo\\src\\app.css",
    ]) {
      const transformed = appendHarnessCssSource(sampleAppCss, id);
      expect(transformed, id).not.toBeNull();
      expect(transformed, id).toContain('@source "../index.html";\n@source "../harness";');
    }
  });

  it("leaves non-app.css files and already-annotated stylesheets untouched", () => {
    expect(appendHarnessCssSource(sampleAppCss, "/repo/src/other.css")).toBeNull();
    expect(appendHarnessCssSource(sampleAppCss, "/repo/src/App.svelte")).toBeNull();
    const already = `${sampleAppCss}\n@source "../harness";\n`;
    expect(appendHarnessCssSource(already, "/repo/src/app.css")).toBeNull();
  });

  it("transforms src/app.css through the plugin transform hook", () => {
    const plugin = gitpulseHarnessCssSource();
    const transform = typeof plugin.transform === "function" ? plugin.transform : plugin.transform?.handler;
    expect(typeof transform).toBe("function");
    const result = transform!.call({} as never, sampleAppCss, "/repo/src/app.css", {} as never);
    expect(result).toMatchObject({
      code: expect.stringContaining('@source "../harness";'),
      map: null,
    });
    expect(transform!.call({} as never, sampleAppCss, "/repo/src/other.css", {} as never)).toBeNull();
  });
});
