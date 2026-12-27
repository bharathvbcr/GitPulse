// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { fileURLToPath } from "node:url";
import { defineConfig, type Plugin } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import tailwindcss from "@tailwindcss/vite";
import { isTauriHookEnv, portFromEnv } from "./scripts/dev-port.mjs";
import { appVersion, appBuild } from "./scripts/app-version.mjs";
import { privateSourceMaps } from "./scripts/build-evidence.mjs";
import { gitpulseIgnoreNestedWorktrees } from "./scripts/vite-watch.mjs";

const diagnosticsChannelStandIn = fileURLToPath(new URL("./src/lib/terminal/diagnosticsChannel.ts", import.meta.url));

/**
 * Entry-chunk ceiling. Vendor runtimes (svelte, xterm, lucide, tauri) are split
 * out by `gitpulseManualChunk`, so this bounds FIRST-PARTY application code
 * only — its job is to catch a dependency accidentally landing in the entry
 * chunk, which shows up as a jump of tens of kilobytes, not as steady growth.
 *
 * Measured at 754 KB after the diff file rail; 720 KB after the Work view and
 * provenance badges; 708 KB before
 * them; 692 KB after the control-plane Phase 4 agent launcher and grants pass;
 * 680 KB after the repository-surface pass; 656 KB before it, 648 KB before
 * the parked-operation work. Growth is first-party: across all of these the
 * vendor chunks are unchanged except `vendor-icons`, which moved 158.5 → 159.9
 * KB for two new lucide glyphs. The rail added three more glyphs and left
 * every other vendor chunk byte-identical. That comparison is the check to run before
 * raising this again — a jump with vendor chunks unchanged is app code, a jump
 * with them changed is a dependency that leaked into the entry chunk.
 *
 * The plugin/MCP, insights and Work-view pass then took it to 853 KB, past
 * this ceiling. Running the comparison above said app code, not a leaked
 * dependency — so the answer was to stop shipping views nobody has opened yet
 * rather than to raise the number. Eleven tab views now load as their own
 * chunks (`LazyView`, pinned by `src/App.test.ts`), which put the entry chunk
 * at 543 KB and — because `TerminalPanel` went with them — took the 334 KB
 * xterm runtime out of startup entirely: 204 KB transferred on launch against
 * roughly 590 KB before. Prefer that move to raising this again; the ceiling
 * is only useful while it is lower than what the app would otherwise grow to.
 *
 * It grew back to 778 KB (2 KB under the old 780 KB ceiling) by 2026-10-08.
 * Code and History then went lazy too, taking `main` to 564 KB, and the
 * ceiling came down to 640 KB so a tens-of-KB leak still trips it.
 */
export const MAX_PRODUCTION_CHUNK_BYTES = 640_000;
/** Total eager JS bytes reachable from `main` at startup (baseline: 1,556,581 bytes). */
export const MAX_EAGER_JS_BYTES = 1_400_000;
/** Total eager CSS bytes reachable from `main` at startup (baseline: 199,300 bytes). */
export const MAX_EAGER_CSS_BYTES = 180_000;

export interface BundleBudgetLimits {
  maxChunkBytes: number;
  maxEagerJsBytes: number;
  maxEagerCssBytes: number;
}

export interface BundleBudgetReport {
  mainChunkBytes: number;
  eagerJsBytes: number;
  eagerJsChunks: number;
  eagerCssBytes: number;
  eagerCssFiles: number;
  violations: string[];
}

interface BudgetBundleChunk {
  type: "chunk";
  fileName: string;
  name?: string;
  isEntry?: boolean;
  code: string;
  imports?: readonly string[];
  viteMetadata?: { importedCss?: Set<string> };
}

interface BudgetBundleAsset {
  type: "asset";
  fileName: string;
  source: string | Uint8Array;
}

type BudgetBundleEntry = BudgetBundleChunk | BudgetBundleAsset;

function assetByteLength(source: string | Uint8Array): number {
  return typeof source === "string" ? Buffer.byteLength(source, "utf8") : source.byteLength;
}

/**
 * Evaluates per-chunk, total eager JS, and total eager CSS budgets over a
 * Rollup/Vite output bundle. Pure function so unit tests can exercise all
 * failure modes without running a full build.
 */
export function evaluateBundleBudget(
  bundle: Record<string, BudgetBundleEntry>,
  limits: BundleBudgetLimits = {
    maxChunkBytes: MAX_PRODUCTION_CHUNK_BYTES,
    maxEagerJsBytes: MAX_EAGER_JS_BYTES,
    maxEagerCssBytes: MAX_EAGER_CSS_BYTES,
  },
): BundleBudgetReport {
  const violations: string[] = [];
  const chunksByFile = new Map<string, BudgetBundleChunk>();
  const assetsByFile = new Map<string, BudgetBundleAsset>();
  let mainEntry: BudgetBundleChunk | undefined;

  for (const output of Object.values(bundle)) {
    if (output.type === "chunk") {
      chunksByFile.set(output.fileName, output);
      const bytes = Buffer.byteLength(output.code, "utf8");
      if (bytes > limits.maxChunkBytes) {
        violations.push(
          `production chunk ${output.fileName} is ${bytes} bytes; ` +
            `the GitPulse limit is ${limits.maxChunkBytes} bytes`,
        );
      }
      if (output.isEntry && (output.name === "main" || output.fileName.includes("main"))) {
        mainEntry = output;
      }
    } else if (output.type === "asset") {
      assetsByFile.set(output.fileName, output);
    }
  }

  const visitedChunks = new Set<string>();
  const eagerCssSet = new Set<string>();
  if (mainEntry) {
    const queue: BudgetBundleChunk[] = [mainEntry];
    visitedChunks.add(mainEntry.fileName);
    while (queue.length > 0) {
      const current = queue.shift()!;
      for (const cssFile of current.viteMetadata?.importedCss ?? []) {
        eagerCssSet.add(cssFile);
      }
      for (const imported of current.imports ?? []) {
        if (visitedChunks.has(imported)) continue;
        const target = chunksByFile.get(imported);
        if (!target) continue;
        visitedChunks.add(imported);
        queue.push(target);
      }
    }
  }

  let eagerJsBytes = 0;
  for (const fileName of visitedChunks) {
    const chunk = chunksByFile.get(fileName);
    if (chunk) eagerJsBytes += Buffer.byteLength(chunk.code, "utf8");
  }

  let eagerCssBytes = 0;
  for (const cssFile of eagerCssSet) {
    const asset = assetsByFile.get(cssFile);
    if (asset) eagerCssBytes += assetByteLength(asset.source);
  }

  const mainChunkBytes = mainEntry ? Buffer.byteLength(mainEntry.code, "utf8") : 0;

  if (eagerJsBytes > limits.maxEagerJsBytes) {
    violations.push(
      `eager JS total is ${eagerJsBytes} bytes across ${visitedChunks.size} chunks; ` +
        `the GitPulse limit is ${limits.maxEagerJsBytes} bytes`,
    );
  }
  if (eagerCssBytes > limits.maxEagerCssBytes) {
    violations.push(
      `eager CSS total is ${eagerCssBytes} bytes across ${eagerCssSet.size} files; ` +
        `the GitPulse limit is ${limits.maxEagerCssBytes} bytes`,
    );
  }

  return {
    mainChunkBytes,
    eagerJsBytes,
    eagerJsChunks: visitedChunks.size,
    eagerCssBytes,
    eagerCssFiles: eagerCssSet.size,
    violations,
  };
}

/**
 * Keep independently cacheable runtimes out of the application entry chunk.
 * Vite normalizes module ids, but replacing separators keeps this deterministic
 * when the same configuration is exercised directly on Windows.
 *
 * `@lucide/svelte` is deliberately NOT listed. Naming a chunk here forces every
 * module of that package into it regardless of who imports it, and because the
 * header imports five glyphs the whole chunk then loads at startup. Measured on
 * this tree: 402 distinct icons across 60 files, 120 of them reachable only
 * through a `LazyView` boundary — so a third of a 176 KB chunk was parsed at
 * boot for views the session may never open, which is precisely what splitting
 * those views was meant to avoid. Left unlisted, Rollup's own shared-chunk pass
 * puts glyphs used by both graphs in a common chunk and lazy-only glyphs inside
 * the view chunk that needs them.
 *
 * Each icon is its own module, so this does not fragment the build the way an
 * unsplit monolithic package would: an icon is placed with its importers.
 */
export function gitpulseManualChunk(id: string): string | undefined {
  const normalized = id.replaceAll("\\", "/");
  if (!normalized.includes("/node_modules/")) return undefined;
  // Off by default, and it brings a font parser: it loads when someone turns it on.
  if (normalized.includes("/node_modules/@xterm/addon-ligatures/")) return "vendor-xterm-ligatures";
  if (normalized.includes("/node_modules/@xterm/addon-")) return "vendor-xterm-addons";
  if (normalized.includes("/node_modules/@xterm/")) return "vendor-xterm";
  if (normalized.includes("/node_modules/@lucide/svelte/")) return undefined;
  if (normalized.includes("/node_modules/svelte/")) return "vendor-svelte";
  if (normalized.includes("/node_modules/@tauri-apps/")) return "vendor-tauri";
  return "vendor";
}

/** Fail the build if later imports silently recreate the monolithic bundle. */
export function gitpulseBundleBudget(limits?: BundleBudgetLimits): Plugin {
  return {
    name: "gitpulse-bundle-budget",
    apply: "build",
    enforce: "post",
    generateBundle(_options, bundle) {
      const report = evaluateBundleBudget(
        bundle as unknown as Record<string, BudgetBundleEntry>,
        limits,
      );
      this.info(
        `[gitpulse-bundle-budget] main=${report.mainChunkBytes} B, ` +
          `eager JS=${report.eagerJsBytes} B (${report.eagerJsChunks} chunks), ` +
          `eager CSS=${report.eagerCssBytes} B (${report.eagerCssFiles} files)`,
      );
      if (report.violations.length > 0) {
        this.error(report.violations.join("\n"));
      }
    },
  };
}

/**
 * WKWebView cannot apply Vite's ESM/CSS hot swap (`module.default` is
 * undefined, then the web content process dies). A full reload is slower
 * than HMR but leaves the webview in a known-good state; in-flight Tauri
 * IPC callbacks still warn, and diagnostics drops that host chatter.
 *
 * Decision is a pure function so tests cover the Tauri/browser split without
 * constructing a Vite plugin context. `modules: []` suppresses ESM HMR;
 * `undefined` leaves Vite's default HMR path alone.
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

/**
 * Appends `@source "../harness";` to `src/app.css` in Vite serve mode so
 * development and browser regression harnesses get Tailwind utilities used
 * only in `harness/` without scanning 3+ MB of test fixtures into production
 * CSS builds. Pure helper so unit tests can exercise it directly.
 */
export function appendHarnessCssSource(code: string, id: string): string | null {
  const cleanId = id.split("?", 1)[0].replaceAll("\\", "/");
  if (!cleanId.endsWith("/src/app.css")) return null;
  if (code.includes('@source "../harness"')) return null;
  const anchor = '@source "../index.html";';
  const index = code.indexOf(anchor);
  if (index !== -1) {
    const insertAt = index + anchor.length;
    return `${code.slice(0, insertAt)}\n@source "../harness";${code.slice(insertAt)}`;
  }
  return `${code}\n@source "../harness";\n`;
}

/**
 * Serve-only plugin that injects `harness/` into Tailwind's scan sources when
 * transforming `src/app.css` during `vite dev` and `scripts/browser-regressions.mjs`.
 */
export function gitpulseHarnessCssSource(): Plugin {
  return {
    name: "gitpulse-harness-css-source",
    apply: "serve",
    enforce: "pre",
    transform(code, id) {
      const updated = appendHarnessCssSource(code, id);
      return updated === null ? null : { code: updated, map: null };
    },
  };
}

// https://vitejs.dev/config/
const buildStamp = appBuild();
export default defineConfig({
  plugins: [
    gitpulseHarnessCssSource(),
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
  // The ligature addon bundles a Node-only import that it calls as it loads (see the stand-in).
  resolve: { alias: { "node:diagnostics_channel": diagnosticsChannelStandIn } },
  // The terminal worker (`src/lib/terminal/rust/worker.ts`) imports modules.
  worker: { format: "es" },
  build: {
    // Pinned to Vite 8's own default ("baseline-widely-available") so a Vite
    // upgrade cannot silently raise the oldest webview that parses the bundle:
    // WKWebView/WebKitGTK follow the system WebKit, WebView2 follows Edge.
    target: ["safari16.4", "chrome111", "edge111"],
    sourcemap: "hidden",
    rollupOptions: {
      input: { main: "index.html", status: "status.html" },
      output: {
        manualChunks: gitpulseManualChunk,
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
