import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  GITPULSE_CODE_SPLITTING_MIN_SIZE,
  GITPULSE_VENDOR_GROUPS,
  MAX_PRODUCTION_CHUNK_BYTES,
  gitpulseBundleBudget,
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

  it("configures Rolldown codeSplitting vendor groups in priority order and leaves lucide unclaimed", () => {
    expect(GITPULSE_CODE_SPLITTING_MIN_SIZE).toBeGreaterThanOrEqual(2_000);
    expect(GITPULSE_VENDOR_GROUPS.map((g) => g.name)).toEqual([
      "vendor-xterm-addons",
      "vendor-xterm",
      "vendor-svelte",
      "vendor-tauri",
      "vendor",
    ]);
    for (let i = 1; i < GITPULSE_VENDOR_GROUPS.length; i++) {
      expect(GITPULSE_VENDOR_GROUPS[i - 1].priority).toBeGreaterThan(
        GITPULSE_VENDOR_GROUPS[i].priority,
      );
    }
    const lucideId = "/repo/node_modules/@lucide/svelte/dist/icons/bug.js";
    expect(GITPULSE_VENDOR_GROUPS.some((g) => g.test(lucideId))).toBe(false);
    const lucideWinId = "C:\\repo\\node_modules\\@lucide\\svelte\\dist\\icons\\bug.js";
    expect(GITPULSE_VENDOR_GROUPS.some((g) => g.test(lucideWinId))).toBe(false);
  });
});

describe("gitpulseBundleBudget", () => {
  it("registers generateBundle in post order so it measures final bytes after __vite__mapDeps injection", () => {
    const plugin = gitpulseBundleBudget();
    expect(plugin.name).toBe("gitpulse-bundle-budget");
    expect(plugin.apply).toBe("build");
    expect(plugin.generateBundle).toMatchObject({ order: "post" });
    expect(typeof (plugin.generateBundle as { handler?: unknown }).handler).toBe("function");
  });

  it("fails chunks exceeding MAX_PRODUCTION_CHUNK_BYTES and allows chunks at the limit", () => {
    const plugin = gitpulseBundleBudget();
    const hook = plugin.generateBundle as {
      order: string;
      handler: (
        this: { error: (message: string) => void },
        options: unknown,
        bundle: Record<string, { type: string; fileName: string; code: string }>,
      ) => void;
    };
    const error = vi.fn();
    hook.handler.call({ error }, {}, {
      "assets/main.js": {
        type: "chunk",
        fileName: "assets/main.js",
        code: "a".repeat(MAX_PRODUCTION_CHUNK_BYTES),
      },
    });
    expect(error).not.toHaveBeenCalled();

    hook.handler.call({ error }, {}, {
      "assets/main.js": {
        type: "chunk",
        fileName: "assets/main.js",
        code: "a".repeat(MAX_PRODUCTION_CHUNK_BYTES + 1),
      },
    });
    expect(error).toHaveBeenCalledWith(
      expect.stringContaining(`assets/main.js is ${MAX_PRODUCTION_CHUNK_BYTES + 1} bytes`),
    );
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
