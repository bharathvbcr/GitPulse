import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  evaluateStartupManifestBudget,
  extractStartupAssetsFromHtml,
  FORBIDDEN_STARTUP_MODULES,
  gitpulseBundleBudget,
  gitpulseCodeSplitting,
  gitpulseTauriFullReload,
  MAX_PRODUCTION_CHUNK_BYTES,
  MAX_STARTUP_ASSET_COUNT,
  MAX_STARTUP_RAW_BYTES,
  tauriHotUpdateDecision,
  type BundleEntryLike,
} from "../vite.config.ts";
import vitestConfig from "../vitest.config.ts";

const tsconfig = JSON.parse(
  readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "tsconfig.json"), "utf8"),
) as { compilerOptions?: { types?: string[] }; include?: string[] };

function matchCodeSplittingGroup(id: string): string | undefined {
  const groups = [...gitpulseCodeSplitting.groups].sort(
    (a, b) => (b.priority ?? 0) - (a.priority ?? 0),
  );
  for (const group of groups) {
    if ("tags" in group && group.tags?.length) continue;
    const test = group.test;
    const matched = typeof test === "function" ? test(id) : test.test(id);
    if (matched) return group.name;
  }
  return undefined;
}

describe("gitpulseCodeSplitting", () => {
  it("isolates the large runtimes from the application entry", () => {
    expect(matchCodeSplittingGroup("/repo/node_modules/@xterm/xterm/lib/xterm.js")).toBe(
      "vendor-xterm",
    );
    // Deliberately unclaimed: a named chunk would hoist EVERY glyph into one
    // startup chunk, including the 120 that only lazily-loaded views import.
    // Rolldown places each icon with its importers instead.
    expect(
      matchCodeSplittingGroup("/repo/node_modules/@lucide/svelte/dist/icons/bug.js"),
    ).toBeUndefined();
    expect(matchCodeSplittingGroup("/repo/node_modules/svelte/src/internal/client/index.js")).toBe(
      "vendor-svelte",
    );
    expect(matchCodeSplittingGroup("/repo/node_modules/@tauri-apps/api/core.js")).toBe(
      "vendor-tauri",
    );
  });

  it("is cross-platform and leaves lazy application views unmanaged", () => {
    expect(matchCodeSplittingGroup("C:\\repo\\node_modules\\@xterm\\addon-webgl\\lib.js")).toBe(
      "vendor-xterm-addons",
    );
    expect(matchCodeSplittingGroup("C:\\repo\\node_modules\\@xterm\\xterm\\lib\\xterm.js")).toBe(
      "vendor-xterm",
    );
    expect(matchCodeSplittingGroup("/repo/src/lib/components/CoverageViewer.svelte")).toBeUndefined();
    expect(matchCodeSplittingGroup("/repo/node_modules/tiny-package/index.js")).toBe("vendor");
  });

  it("uses $initial tag for app-shared so lazy modules can never be pulled into startup", () => {
    const sharedGroup = gitpulseCodeSplitting.groups.find((g) => g.name === "app-shared");
    expect(sharedGroup).toBeDefined();
    expect("tags" in sharedGroup! ? sharedGroup.tags : undefined).toEqual(["$initial"]);
  });
});

describe("gitpulseBundleBudget and startup manifest gate", () => {
  it("registers generateBundle with order: post so it inspects final emitted chunks and index.html", () => {
    const plugin = gitpulseBundleBudget();
    expect(plugin.name).toBe("gitpulse-bundle-budget");
    expect(plugin.apply).toBe("build");
    expect(plugin.generateBundle).toMatchObject({ order: "post" });
  });

  it("keeps MAX_PRODUCTION_CHUNK_BYTES at or below 640_000 and guards lazy modules", () => {
    expect(MAX_PRODUCTION_CHUNK_BYTES).toBe(640_000);
    expect(MAX_STARTUP_RAW_BYTES).toBeLessThanOrEqual(1_480_000);
    expect(MAX_STARTUP_ASSET_COUNT).toBeLessThan(82);
    expect(FORBIDDEN_STARTUP_MODULES).toContain("src/lib/stores/taskPrefsStore.ts");
    expect(FORBIDDEN_STARTUP_MODULES).toContain("src/lib/stores/agentPrefsStore.ts");
    expect(FORBIDDEN_STARTUP_MODULES).toContain("src/lib/stores/appearanceThemesStore.ts");
    expect(FORBIDDEN_STARTUP_MODULES).toContain("src/lib/ui/taskBoardViews.ts");
    expect(FORBIDDEN_STARTUP_MODULES).toContain("src/lib/ui/appearance/presets.ts");
    expect(FORBIDDEN_STARTUP_MODULES).toContain("src/lib/codeintel/codeMap.ts");
  });

  it("extracts script, modulepreload, and stylesheet references from index.html", () => {
    const html = `
      <!doctype html>
      <html>
        <head>
          <script type="module" crossorigin src="/assets/main-abc.js"></script>
          <link rel="modulepreload" crossorigin href="./assets/app-shared-def.js">
          <link rel="stylesheet" crossorigin href="/assets/main-ghi.css">
          <link rel="icon" href="/favicon.ico">
        </head>
      </html>
    `;
    expect(extractStartupAssetsFromHtml(html)).toEqual([
      "assets/main-abc.js",
      "assets/app-shared-def.js",
      "assets/main-ghi.css",
    ]);
  });

  it("passes when chunks, startup raw size, asset count, and module graph are within budget", () => {
    const bundle: Record<string, BundleEntryLike> = {
      "index.html": {
        type: "asset",
        fileName: "index.html",
        source: '<script type="module" src="/assets/main.js"></script><link rel="stylesheet" href="/assets/main.css">',
      },
      "assets/main.js": {
        type: "chunk",
        fileName: "assets/main.js",
        code: "console.log('ok');",
        moduleIds: ["/repo/src/main.ts", "/repo/src/lib/stores/interfaceStore.ts"],
      },
      "assets/main.css": {
        type: "asset",
        fileName: "assets/main.css",
        source: "body{}",
      },
    };
    const report = evaluateStartupManifestBudget(bundle);
    expect(report.ok).toBe(true);
    expect(report.violations).toEqual([]);
    expect(report.metrics.startupAssetCount).toBe(2);
  });

  it("fails on oversized chunks, total startup raw bytes, asset count, and forbidden startup modules", () => {
    const bundle: Record<string, BundleEntryLike> = {
      "index.html": {
        type: "asset",
        fileName: "index.html",
        source:
          '<script type="module" src="/assets/main.js"></script>' +
          '<link rel="modulepreload" href="/assets/extra.js">' +
          '<link rel="stylesheet" href="/assets/main.css">',
      },
      "assets/main.js": {
        type: "chunk",
        fileName: "assets/main.js",
        code: "x".repeat(120),
        moduleIds: ["/repo/src/lib/ui/appearance/presets.ts"],
      },
      "assets/extra.js": {
        type: "chunk",
        fileName: "assets/extra.js",
        code: "y".repeat(60),
        moduleIds: ["C:\\repo\\src\\lib\\codeintel\\codeMap.ts"],
      },
      "assets/main.css": {
        type: "asset",
        fileName: "assets/main.css",
        source: "z".repeat(40),
      },
    };
    const report = evaluateStartupManifestBudget(bundle, {
      maxChunkBytes: 100,
      maxStartupRawBytes: 150,
      maxStartupAssetCount: 2,
      forbiddenStartupModules: [
        "src/lib/ui/appearance/presets.ts",
        "src/lib/codeintel/codeMap.ts",
      ],
    });
    expect(report.ok).toBe(false);
    expect(report.violations).toEqual([
      "production chunk assets/main.js is 120 bytes; the GitPulse limit is 100 bytes",
      "forbidden lazy module src/lib/ui/appearance/presets.ts is reachable at startup via assets/main.js",
      "forbidden lazy module src/lib/codeintel/codeMap.ts is reachable at startup via assets/extra.js",
      "startup manifest total raw size is 220 bytes; the GitPulse limit is 150 bytes",
      "startup manifest loads 3 assets; the GitPulse limit is 2 assets",
    ]);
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
