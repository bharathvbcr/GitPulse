import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import viteConfig, {
  gitpulseBundleBudget,
  gitpulseCodeSplitting,
  gitpulseCodeSplittingGroup,
  gitpulseTauriFullReload,
  tauriHotUpdateDecision,
} from "../vite.config.ts";
import vitestConfig from "../vitest.config.ts";

const tsconfig = JSON.parse(
  readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "tsconfig.json"), "utf8"),
) as { compilerOptions?: { types?: string[] }; include?: string[] };

describe("gitpulseCodeSplittingGroup", () => {
  it("isolates the large runtimes from the application entry", () => {
    expect(gitpulseCodeSplittingGroup("/repo/node_modules/@xterm/xterm/lib/xterm.js")).toBe(
      "vendor-xterm",
    );
    // Deliberately unclaimed: a named chunk would hoist EVERY glyph into one
    // startup chunk, including the 120 that only lazily-loaded views import.
    // Rolldown places each icon with its importers instead.
    expect(
      gitpulseCodeSplittingGroup("/repo/node_modules/@lucide/svelte/dist/icons/bug.js"),
    ).toBeUndefined();
    expect(gitpulseCodeSplittingGroup("/repo/node_modules/svelte/src/internal/client/index.js")).toBe(
      "vendor-svelte",
    );
    expect(gitpulseCodeSplittingGroup("/repo/node_modules/@tauri-apps/api/core.js")).toBe(
      "vendor-tauri",
    );
  });

  it("is cross-platform and leaves application modules in the entry graph", () => {
    expect(gitpulseCodeSplittingGroup("C:\\repo\\node_modules\\@xterm\\addon-webgl\\lib.js")).toBe(
      "vendor-xterm-addons",
    );
    expect(gitpulseCodeSplittingGroup("C:\\repo\\node_modules\\@xterm\\xterm\\lib\\xterm.js")).toBe(
      "vendor-xterm",
    );
    expect(
      gitpulseCodeSplittingGroup("/repo/src/lib/components/CoverageViewer.svelte"),
    ).toBeUndefined();
    expect(gitpulseCodeSplittingGroup("/repo/node_modules/tiny-package/index.js")).toBe("vendor");
  });

  it("sets a minimum chunk size threshold and coalesces startup shared chunks without capturing lucide", () => {
    expect(gitpulseCodeSplitting.minSize).toBeGreaterThan(0);
    const names = gitpulseCodeSplitting.groups.map((g) => g.name);
    expect(names).toEqual([
      "vendor-xterm-addons",
      "vendor-xterm",
      "vendor-svelte",
      "vendor-tauri",
      "vendor",
      "shared",
      "shared-lazy",
    ]);
    for (const group of gitpulseCodeSplitting.groups) {
      expect(group.test("/repo/node_modules/@lucide/svelte/dist/icons/bug.js")).toBe(false);
    }
  });

  it("enables strictExecutionOrder so entriesAware subgroup merging cannot break module init order", () => {
    const output = (
      viteConfig as {
        build?: { rolldownOptions?: { output?: { strictExecutionOrder?: boolean } } };
      }
    ).build?.rolldownOptions?.output;
    expect(output?.strictExecutionOrder).toBe(true);
  });
});

describe("gitpulseBundleBudget", () => {
  it("registers a post-order generateBundle hook so it measures final emitted chunk sizes", () => {
    const plugin = gitpulseBundleBudget();
    expect(plugin.name).toBe("gitpulse-bundle-budget");
    expect(plugin.apply).toBe("build");
    expect(plugin.generateBundle).toMatchObject({ order: "post" });
    expect(typeof (plugin.generateBundle as { handler?: unknown }).handler).toBe("function");
  });

  it("fails the build when a final chunk exceeds 640,000 bytes", () => {
    const plugin = gitpulseBundleBudget();
    const hook = plugin.generateBundle as {
      order: "post";
      handler: (this: { error: (msg: string) => never }, options: unknown, bundle: Record<string, unknown>) => void;
    };
    const errors: string[] = [];
    const ctx = {
      error(msg: string): never {
        errors.push(msg);
        throw new Error(msg);
      },
    };
    expect(() =>
      hook.handler.call(ctx, {}, {
        "assets/main.js": { type: "chunk", fileName: "assets/main.js", code: "a".repeat(640_000) },
      }),
    ).not.toThrow();
    expect(() =>
      hook.handler.call(ctx, {}, {
        "assets/main.js": { type: "chunk", fileName: "assets/main.js", code: "a".repeat(640_001) },
      }),
    ).toThrow(/640001 bytes/);
    expect(errors).toHaveLength(1);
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
