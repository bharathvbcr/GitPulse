import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  gitpulseBundleBudget,
  gitpulseManualChunk,
  gitpulseTauriFullReload,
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
  it("runs after import analysis with a 640,000 byte default cap", () => {
    expect(MAX_PRODUCTION_CHUNK_BYTES).toBe(640_000);
    const plugin = gitpulseBundleBudget();
    expect(plugin.name).toBe("gitpulse-bundle-budget");
    expect(plugin.apply).toBe("build");
    expect(plugin.enforce).toBe("post");
    expect(plugin.generateBundle).toMatchObject({ order: "post" });
  });

  it("fails the build with filename and byte count when a chunk exceeds the budget", () => {
    const plugin = gitpulseBundleBudget(100);
    const hook = plugin.generateBundle;
    expect(hook && typeof hook === "object" && "handler" in hook).toBe(true);
    const handler = (hook as { handler: (options: unknown, bundle: Record<string, unknown>) => void }).handler;
    const error = vi.fn();

    handler.call({ error }, {}, {
      "assets/main-ok.js": { type: "chunk", fileName: "assets/main-ok.js", code: "a".repeat(100) },
      "assets/logo.svg": { type: "asset", fileName: "assets/logo.svg", source: "x".repeat(500) },
    });
    expect(error).not.toHaveBeenCalled();

    handler.call({ error }, {}, {
      "assets/main-over.js": { type: "chunk", fileName: "assets/main-over.js", code: "a".repeat(101) },
    });
    expect(error).toHaveBeenCalledTimes(1);
    expect(error).toHaveBeenCalledWith(
      "production chunk assets/main-over.js is 101 bytes; the GitPulse limit is 100 bytes",
    );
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
