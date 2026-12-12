import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  MAX_PRODUCTION_CHUNK_BYTES,
  MAX_STARTUP_PRELOAD_JS_BYTES,
  gitpulseBundleBudget,
  gitpulseManualChunk,
  gitpulseTauriFullReload,
  startupPreloadJsPaths,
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

describe("gitpulseBundleBudget", () => {
  type BundleEntry =
    | { type: "chunk"; fileName: string; code: string }
    | { type: "asset"; fileName: string; source: string | Uint8Array };

  function runBudget(
    bundle: Record<string, BundleEntry>,
    limits?: { maxChunkBytes?: number; maxStartupPreloadJsBytes?: number },
  ): string[] {
    const plugin = gitpulseBundleBudget(limits);
    const errors: string[] = [];
    const hook = plugin.generateBundle as {
      order: string;
      handler: (this: { error: (msg: string) => void }, opts: unknown, bundle: Record<string, BundleEntry>) => void;
    };
    hook.handler.call({ error: (msg) => errors.push(msg) }, {}, bundle);
    return errors;
  }

  it("enforces post-hook ordering so final Vite-transformed chunks and index.html are measured", () => {
    const plugin = gitpulseBundleBudget();
    expect(plugin.name).toBe("gitpulse-bundle-budget");
    expect(plugin.apply).toBe("build");
    expect(plugin.enforce).toBe("post");
    expect(plugin.generateBundle).toMatchObject({ order: "post" });
    expect(MAX_PRODUCTION_CHUNK_BYTES).toBe(640_000);
    expect(MAX_STARTUP_PRELOAD_JS_BYTES).toBeLessThan(1_533_370);
  });

  it("parses startup JS paths from emitted index.html script and preload tags", () => {
    const html = [
      '<!doctype html><html><head>',
      '<script type="module" crossorigin src="/assets/main-abc.js"></script>',
      '<link rel="modulepreload" crossorigin href="/assets/shared-1.js">',
      '<link href="./assets/shared-2.mjs?v=1" rel="preload" as="script">',
      '<link rel="modulepreload" href="/assets/shared-1.js">',
      '<link rel="stylesheet" href="/assets/main-abc.css">',
      '<script src="https://example.com/external.js"></script>',
      '</head></html>',
    ].join("\n");
    expect(startupPreloadJsPaths(html)).toEqual([
      "assets/main-abc.js",
      "assets/shared-1.js",
      "assets/shared-2.mjs",
    ]);
  });

  it("fails when a single production chunk exceeds the per-chunk budget", () => {
    const errors = runBudget(
      {
        "assets/main.js": { type: "chunk", fileName: "assets/main.js", code: "x".repeat(200) },
      },
      { maxChunkBytes: 100, maxStartupPreloadJsBytes: 1000 },
    );
    expect(errors).toHaveLength(1);
    expect(errors[0]).toContain("assets/main.js");
    expect(errors[0]).toContain("200 bytes");
  });

  it("fails when total startup-preloaded JS exceeds the index.html budget even if every chunk is under the per-chunk cap", () => {
    const html = [
      '<script type="module" src="/assets/main.js"></script>',
      '<link rel="modulepreload" href="/assets/shared.js">',
    ].join("");
    const errors = runBudget(
      {
        "index.html": { type: "asset", fileName: "index.html", source: html },
        "assets/main.js": { type: "chunk", fileName: "assets/main.js", code: "a".repeat(80) },
        "assets/shared.js": { type: "chunk", fileName: "assets/shared.js", code: "b".repeat(80) },
        "assets/lazy.js": { type: "chunk", fileName: "assets/lazy.js", code: "c".repeat(90) },
      },
      { maxChunkBytes: 100, maxStartupPreloadJsBytes: 150 },
    );
    expect(errors).toHaveLength(1);
    expect(errors[0]).toContain("160 bytes across 2 files");
    expect(errors[0]).toContain("150 bytes");
  });

  it("passes when chunks and startup-preloaded JS stay within both limits (ignoring unpreloaded lazy chunks)", () => {
    const html = '<script type="module" src="/assets/main.js"></script>';
    const errors = runBudget(
      {
        "index.html": { type: "asset", fileName: "index.html", source: html },
        "assets/main.js": { type: "chunk", fileName: "assets/main.js", code: "a".repeat(80) },
        "assets/lazy.js": { type: "chunk", fileName: "assets/lazy.js", code: "c".repeat(90) },
      },
      { maxChunkBytes: 100, maxStartupPreloadJsBytes: 150 },
    );
    expect(errors).toEqual([]);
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
