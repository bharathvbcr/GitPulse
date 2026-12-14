import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  MAX_PRODUCTION_CHUNK_BYTES,
  MAX_STARTUP_CHUNK_COUNT,
  MAX_STARTUP_JS_BYTES,
  analyzeStartupPreload,
  gitpulseBundleBudget,
  gitpulseCodeSplitting,
  gitpulseManualChunk,
  gitpulseTauriFullReload,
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

describe("gitpulseCodeSplitting", () => {
  const byName = new Map(gitpulseCodeSplitting.groups.map((g) => [g.name, g]));

  it("isolates vendor runtimes and never hoists @lucide/svelte into an unconditional vendor chunk", () => {
    expect(byName.get("vendor-xterm-addons")?.test("/repo/node_modules/@xterm/addon-webgl/lib.js")).toBe(true);
    expect(byName.get("vendor-xterm")?.test("/repo/node_modules/@xterm/xterm/lib/xterm.js")).toBe(true);
    expect(byName.get("vendor-svelte")?.test("/repo/node_modules/svelte/src/internal/client/index.js")).toBe(true);
    expect(byName.get("vendor-tauri")?.test("/repo/node_modules/@tauri-apps/api/core.js")).toBe(true);
    expect(byName.get("vendor")?.test("/repo/node_modules/tiny-package/index.js")).toBe(true);

    const lucideIcon = "/repo/node_modules/@lucide/svelte/dist/icons/bug.js";
    for (const vendorGroup of ["vendor-xterm-addons", "vendor-xterm", "vendor-svelte", "vendor-tauri", "vendor"]) {
      expect(byName.get(vendorGroup)?.test(lucideIcon), vendorGroup).toBe(false);
    }
  });

  it("scopes startup consolidation groups to $initial so lazy-only views and icons never merge into startup", () => {
    const shared = byName.get("startup-shared");
    expect(shared?.tags).toEqual(["$initial"]);
    expect(shared?.includeDependenciesRecursively).toBe(false);
    // status.html-only desktop modules and components must stay out of startup-shared.
    expect(shared?.test("/repo/src/lib/desktop/StatusApp.svelte")).toBe(false);
    expect(shared?.test("/repo/src/lib/desktop/menuState.ts")).toBe(false);
    expect(shared?.test("/repo/src/lib/components/WorkView.svelte")).toBe(false);
    // Core stores, fixtures, and startup icons consolidate into startup-shared.
    expect(shared?.test("/repo/src/lib/stores/repoStore.ts")).toBe(true);
    expect(shared?.test("/repo/scripts/fixtures/hidden-codepoints.json")).toBe(true);
    expect(shared?.test("/repo/node_modules/@lucide/svelte/dist/icons/bug.js")).toBe(true);
  });
});

describe("gitpulseBundleBudget (post-analysis)", () => {
  it("runs with enforce: 'post' and a post-ordered generateBundle hook", () => {
    const plugin = gitpulseBundleBudget();
    expect(plugin.name).toBe("gitpulse-bundle-budget");
    expect(plugin.enforce).toBe("post");
    expect(plugin.generateBundle).toMatchObject({ order: "post" });
    expect(MAX_PRODUCTION_CHUNK_BYTES).toBe(640_000);
    expect(MAX_STARTUP_CHUNK_COUNT).toBeLessThan(20);
    expect(MAX_STARTUP_JS_BYTES).toBeLessThanOrEqual(1_180_000);
  });

  it("parses startup preload chunks and total bytes from emitted index.html", () => {
    const bundle = {
      "index.html": {
        type: "asset",
        fileName: "index.html",
        source: `<!doctype html><head>
          <script type="module" src="/assets/main-abc.js"></script>
          <link rel="modulepreload" href="/assets/startup-core-def.js">
          <link rel="modulepreload" href="/assets/vendor-svelte-ghi.js">
        </head>`,
      },
      "assets/main-abc.js": { type: "chunk", fileName: "assets/main-abc.js", code: "a".repeat(100) },
      "assets/startup-core-def.js": { type: "chunk", fileName: "assets/startup-core-def.js", code: "b".repeat(50) },
      "assets/vendor-svelte-ghi.js": { type: "chunk", fileName: "assets/vendor-svelte-ghi.js", code: "c".repeat(25) },
      "assets/LazyView-xyz.js": { type: "chunk", fileName: "assets/LazyView-xyz.js", code: "d".repeat(999) },
    };
    const summary = analyzeStartupPreload(bundle);
    expect(summary).toEqual({
      files: [
        { fileName: "assets/main-abc.js", bytes: 100 },
        { fileName: "assets/startup-core-def.js", bytes: 50 },
        { fileName: "assets/vendor-svelte-ghi.js", bytes: 25 },
      ],
      totalBytes: 175,
      chunkCount: 3,
    });
  });

  it("enforces per-chunk byte cap, startup total byte cap, and startup chunk-count cap", () => {
    const runBudget = (
      limits: Parameters<typeof gitpulseBundleBudget>[0],
      bundle: Record<string, { type: string; fileName: string; code?: string; source?: string }>,
    ) => {
      const plugin = gitpulseBundleBudget(limits);
      const hook = plugin.generateBundle as { handler: (opts: unknown, b: typeof bundle) => void };
      const errors: string[] = [];
      hook.handler.call({ error: (msg: string) => errors.push(msg) }, {}, bundle);
      return errors;
    };

    const html = `<script type="module" src="/assets/a.js"></script><link rel="modulepreload" href="/assets/b.js">`;
    const baseBundle = {
      "index.html": { type: "asset", fileName: "index.html", source: html },
      "assets/a.js": { type: "chunk", fileName: "assets/a.js", code: "x".repeat(60) },
      "assets/b.js": { type: "chunk", fileName: "assets/b.js", code: "y".repeat(50) },
    };

    expect(runBudget({ maxChunkBytes: 100, maxStartupBytes: 200, maxStartupChunks: 5 }, baseBundle)).toEqual([]);
    expect(runBudget({ maxChunkBytes: 55, maxStartupBytes: 200, maxStartupChunks: 5 }, baseBundle)[0]).toContain(
      "assets/a.js is 60 bytes",
    );
    expect(runBudget({ maxChunkBytes: 100, maxStartupBytes: 100, maxStartupChunks: 5 }, baseBundle)[0]).toContain(
      "startup preloaded JS is 110 bytes",
    );
    expect(runBudget({ maxChunkBytes: 100, maxStartupBytes: 200, maxStartupChunks: 1 }, baseBundle)[0]).toContain(
      "startup preloads 2 JS chunks",
    );
  });
});
