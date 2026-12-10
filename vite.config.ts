import { defineConfig, type Plugin } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import tailwindcss from "@tailwindcss/vite";
import { isTauriHookEnv, portFromEnv } from "./scripts/dev-port.mjs";
import { appVersion, appBuild } from "./scripts/app-version.mjs";
import { privateSourceMaps } from "./scripts/build-evidence.mjs";
import { gitpulseIgnoreNestedWorktrees } from "./scripts/vite-watch.mjs";

/**
 * Entry-chunk ceiling. Vendor runtimes (svelte, xterm, tauri) are split out by
 * `gitpulseCodeSplitting`, so this bounds FIRST-PARTY application code only —
 * its job is to catch a dependency accidentally landing in the entry chunk.
 */
export const MAX_PRODUCTION_CHUNK_BYTES = 640_000;

/**
 * Post-emit startup manifest ceilings enforced against `dist/index.html`.
 * Baseline before splitting `interfaceStore` and lazy leaks:
 * 82 startup assets, 1,717,902 bytes raw, 650,804-byte `main` chunk,
 * 183,677-byte `interfaceStore` chunk.
 */
export const MAX_STARTUP_RAW_BYTES = 1_480_000;
export const MAX_STARTUP_ASSET_COUNT = 28;

/**
 * Lazy domain modules that must never become reachable from the startup
 * `index.html` module graph.
 */
export const FORBIDDEN_STARTUP_MODULES: readonly string[] = [
  "src/lib/stores/taskPrefsStore.ts",
  "src/lib/stores/agentPrefsStore.ts",
  "src/lib/stores/appearanceThemesStore.ts",
  "src/lib/stores/wallpaperMotionWiring.ts",
  "src/lib/agents/viewModel.ts",
  "src/lib/ui/taskBoardViews.ts",
  "src/lib/ui/taskView.ts",
  "src/lib/workbench/taskHandoff.ts",
  "src/lib/workbench/client.ts",
  "src/lib/mavi/store.svelte.ts",
  "src/lib/ui/appearance/presets.ts",
  "src/lib/codeintel/codeMap.ts",
  "src/lib/codeintel/client.ts",
];

export interface StartupManifestBudgetLimits {
  readonly maxChunkBytes: number;
  readonly maxStartupRawBytes: number;
  readonly maxStartupAssetCount: number;
  readonly forbiddenStartupModules: readonly string[];
}

export const STARTUP_MANIFEST_BUDGET: StartupManifestBudgetLimits = {
  maxChunkBytes: MAX_PRODUCTION_CHUNK_BYTES,
  maxStartupRawBytes: MAX_STARTUP_RAW_BYTES,
  maxStartupAssetCount: MAX_STARTUP_ASSET_COUNT,
  forbiddenStartupModules: FORBIDDEN_STARTUP_MODULES,
};

/**
 * Rolldown `output.codeSplitting` configuration.
 *
 * Keeps independently cacheable runtimes out of the application entry chunk and
 * coalesces small shared modules with `minSize` so startup does not fragment
 * into dozens of tiny preload requests.
 *
 * `@lucide/svelte` is deliberately NOT grouped: naming a chunk for it would
 * hoist lazy-only glyphs into a startup chunk. Left unmanaged, Rolldown places
 * each icon with its importers.
 */
export const gitpulseCodeSplitting = {
  groups: [
    {
      name: "vendor-xterm-addons",
      test: /[\\/]node_modules[\\/]@xterm[\\/]addon-/,
      priority: 30,
    },
    {
      name: "vendor-xterm",
      test: /[\\/]node_modules[\\/]@xterm[\\/]/,
      priority: 20,
    },
    {
      name: "vendor-svelte",
      test: /[\\/]node_modules[\\/]svelte[\\/]/,
      priority: 20,
    },
    {
      name: "vendor-tauri",
      test: /[\\/]node_modules[\\/]@tauri-apps[\\/]/,
      priority: 20,
    },
    {
      name: "app-sidebar",
      test: /[\\/]src[\\/]lib[\\/]components[\\/](?:Sidebar|BranchList|WorktreesPanel|CommitComposer)\.svelte/,
      priority: 15,
      includeDependenciesRecursively: false,
    },
    {
      name: "vendor",
      test: (id: string) => {
        const normalized = id.replaceAll("\\", "/");
        return (
          normalized.includes("/node_modules/") &&
          !normalized.includes("/node_modules/@lucide/svelte/")
        );
      },
      priority: 10,
    },
    {
      name: "app-shared",
      tags: ["$initial" as const],
      test: /[\\/]src[\\/]lib[\\/]/,
      minShareCount: 2,
      priority: 5,
      includeDependenciesRecursively: false,
    },
  ],
};

export interface BundleOutputChunkLike {
  readonly type: "chunk";
  readonly fileName: string;
  readonly code: string;
  readonly moduleIds?: readonly string[];
}

export interface BundleOutputAssetLike {
  readonly type: "asset";
  readonly fileName: string;
  readonly source: string | Uint8Array;
}

export type BundleEntryLike = BundleOutputChunkLike | BundleOutputAssetLike;

export interface StartupManifestBudgetReport {
  readonly ok: boolean;
  readonly violations: string[];
  readonly metrics: {
    readonly maxChunkBytes: number;
    readonly totalStartupRawBytes: number;
    readonly startupAssetCount: number;
  };
}

/** Extracts startup asset paths referenced by `index.html` script/preload/stylesheet tags. */
export function extractStartupAssetsFromHtml(html: string): string[] {
  const assets = new Set<string>();
  const tagPattern = /<(?:script|link)\b[^>]*>/gi;
  for (const match of html.matchAll(tagPattern)) {
    const tag = match[0];
    if (/^<script\b/i.test(tag)) {
      const src = tag.match(/\bsrc=["']([^"']+)["']/i)?.[1];
      if (src) assets.add(src.replace(/^\.?\//, ""));
    } else if (/^<link\b/i.test(tag)) {
      const rel = tag.match(/\brel=["']([^"']+)["']/i)?.[1]?.toLowerCase() ?? "";
      if (rel === "modulepreload" || rel === "stylesheet") {
        const href = tag.match(/\bhref=["']([^"']+)["']/i)?.[1];
        if (href) assets.add(href.replace(/^\.?\//, ""));
      }
    }
  }
  return [...assets];
}

function byteSize(entry: BundleEntryLike): number {
  if (entry.type === "chunk") return Buffer.byteLength(entry.code, "utf8");
  return typeof entry.source === "string"
    ? Buffer.byteLength(entry.source, "utf8")
    : entry.source.byteLength;
}

/**
 * Pure post-emit manifest budget evaluator. Inspects every emitted JS chunk
 * and the `index.html` startup asset graph for chunk size, total startup raw
 * bytes, startup asset count, and forbidden lazy module reachability.
 */
export function evaluateStartupManifestBudget(
  bundle: Readonly<Record<string, BundleEntryLike>>,
  limits: StartupManifestBudgetLimits = STARTUP_MANIFEST_BUDGET,
): StartupManifestBudgetReport {
  const violations: string[] = [];
  let maxChunkBytes = 0;

  for (const output of Object.values(bundle)) {
    if (output.type !== "chunk") continue;
    const bytes = byteSize(output);
    if (bytes > maxChunkBytes) maxChunkBytes = bytes;
    if (bytes > limits.maxChunkBytes) {
      violations.push(
        `production chunk ${output.fileName} is ${bytes} bytes; ` +
          `the GitPulse limit is ${limits.maxChunkBytes} bytes`,
      );
    }
  }

  const indexEntry = bundle["index.html"];
  let totalStartupRawBytes = 0;
  let startupAssetCount = 0;

  if (indexEntry && indexEntry.type === "asset") {
    const html =
      typeof indexEntry.source === "string"
        ? indexEntry.source
        : Buffer.from(indexEntry.source).toString("utf8");
    const startupRefs = extractStartupAssetsFromHtml(html);

    for (const ref of startupRefs) {
      const output = bundle[ref];
      if (!output) continue;
      startupAssetCount += 1;
      totalStartupRawBytes += byteSize(output);

      if (output.type === "chunk" && output.moduleIds) {
        for (const moduleId of output.moduleIds) {
          const normalized = moduleId.replaceAll("\\", "/");
          for (const forbidden of limits.forbiddenStartupModules) {
            if (normalized.endsWith(`/${forbidden}`) || normalized === forbidden) {
              violations.push(
                `forbidden lazy module ${forbidden} is reachable at startup via ${output.fileName}`,
              );
            }
          }
        }
      }
    }

    if (totalStartupRawBytes > limits.maxStartupRawBytes) {
      violations.push(
        `startup manifest total raw size is ${totalStartupRawBytes} bytes; ` +
          `the GitPulse limit is ${limits.maxStartupRawBytes} bytes`,
      );
    }
    if (startupAssetCount > limits.maxStartupAssetCount) {
      violations.push(
        `startup manifest loads ${startupAssetCount} assets; ` +
          `the GitPulse limit is ${limits.maxStartupAssetCount} assets`,
      );
    }
  }

  return {
    ok: violations.length === 0,
    violations,
    metrics: {
      maxChunkBytes,
      totalStartupRawBytes,
      startupAssetCount,
    },
  };
}

/** Fail the build if later imports silently recreate startup bloat or monolithic chunks. */
export function gitpulseBundleBudget(
  limits: StartupManifestBudgetLimits = STARTUP_MANIFEST_BUDGET,
): Plugin {
  return {
    name: "gitpulse-bundle-budget",
    apply: "build",
    generateBundle: {
      order: "post",
      handler(_options, bundle) {
        const report = evaluateStartupManifestBudget(
          bundle as unknown as Readonly<Record<string, BundleEntryLike>>,
          limits,
        );
        if (process.env.GITPULSE_BUDGET_REPORT === "1") {
          const indexEntry = bundle["index.html"];
          if (indexEntry && indexEntry.type === "asset") {
            const html =
              typeof indexEntry.source === "string"
                ? indexEntry.source
                : Buffer.from(indexEntry.source).toString("utf8");
            const refs = extractStartupAssetsFromHtml(html)
              .map((ref) => {
                const entry = bundle[ref] as unknown as BundleEntryLike | undefined;
                return { ref, bytes: entry ? byteSize(entry) : 0 };
              })
              .sort((a, b) => b.bytes - a.bytes);
            console.log(
              `[gitpulse-bundle-budget] assets=${report.metrics.startupAssetCount} total=${report.metrics.totalStartupRawBytes} maxChunk=${report.metrics.maxChunkBytes}`,
            );
            for (const item of refs.slice(0, 25)) {
              console.log(`  ${String(item.bytes).padStart(8)}  ${item.ref}`);
            }
          }
        }
        if (!report.ok) {
          this.error(report.violations.join("\n"));
        }
      },
    },
  };
}

/**
 * WKWebView cannot apply Vite's ESM/CSS hot swap (`module.default` is
 * undefined, then the web content process dies). A full reload is slower
 * than HMR but leaves the webview in a known-good state; in-flight Tauri
 * IPC callbacks still warn, and diagnostics drops that host chatter.
 */
export function tauriHotUpdateDecision(
  env: NodeJS.ProcessEnv,
  environmentName: string,
): { reloadClient: boolean; modules: [] | undefined } {
  if (!isTauriHookEnv(env)) {
    return { reloadClient: false, modules: undefined };
  }
  return { reloadClient: environmentName === "client", modules: [] };
}

/**
 * Intercept HMR *before* vite-plugin-svelte. The Svelte hook compiles and can
 * throw; Vite then skips later plugins — which is how a failed PromptModal
 * reload used to leave App.svelte referencing an undeclared binding.
 */
export function gitpulseTauriFullReload(
  env: NodeJS.ProcessEnv = process.env,
): Plugin {
  return {
    name: "gitpulse-tauri-full-reload",
    hotUpdate: {
      order: "pre",
      handler() {
        const decision = tauriHotUpdateDecision(env, this.environment.name);
        if (decision.reloadClient) {
          this.environment.hot.send({ type: "full-reload" });
        }
        return decision.modules;
      },
    },
  };
}

// https://vitejs.dev/config/
const buildStamp = appBuild();
export default defineConfig({
  plugins: [
    tailwindcss(),
    gitpulseIgnoreNestedWorktrees(),
    gitpulseTauriFullReload(),
    svelte({
      compilerOptions: {
        // Accept handlers crash WKWebView on `module.default`. Off under Tauri
        // so a leaked HMR payload still falls back to a full reload.
        hmr: !isTauriHookEnv(),
      },
    }),
    gitpulseBundleBudget(),
    privateSourceMaps(buildStamp),
  ],
  clearScreen: false,
  // Stamped into diagnostics entries so a log copied after an upgrade says
  // which build actually recorded each line.
  define: {
    __APP_VERSION__: JSON.stringify(appVersion()),
    __APP_BUILD_ID__: JSON.stringify(buildStamp.id),
  },
  build: {
    // Pinned to Vite 8's own default ("baseline-widely-available") so a Vite
    // upgrade cannot silently raise the oldest webview that parses the bundle:
    // WKWebView/WebKitGTK follow the system WebKit, WebView2 follows Edge.
    target: ["safari16.4", "chrome111", "edge111"],
    sourcemap: "hidden",
    rolldownOptions: {
      input: { main: "index.html", status: "status.html" },
      output: {
        codeSplitting: gitpulseCodeSplitting,
      },
    },
  },
  server: {
    port: portFromEnv(),
    strictPort: true,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
});
