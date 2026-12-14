import { defineConfig, type Plugin } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import tailwindcss from "@tailwindcss/vite";
import { isTauriHookEnv, portFromEnv } from "./scripts/dev-port.mjs";
import { appVersion, appBuild } from "./scripts/app-version.mjs";
import { privateSourceMaps } from "./scripts/build-evidence.mjs";
import { gitpulseIgnoreNestedWorktrees } from "./scripts/vite-watch.mjs";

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

/**
 * Total startup JavaScript preloaded by `index.html` (entry `<script>` + every
 * `<link rel="modulepreload">` JS chunk). Measured at 1,533,416 bytes across 79
 * chunks before splitting lazy subsystem facades and consolidating startup
 * shared micro-chunks via Rolldown `codeSplitting`.
 */
export const MAX_STARTUP_JS_BYTES = 1_150_000;

/**
 * Maximum number of startup JS chunks referenced by `index.html` (`<script>` +
 * `<link rel="modulepreload">`). Keeps startup chunk fan-out bounded (< 20).
 */
export const MAX_STARTUP_CHUNK_COUNT = 19;

function normalizeModuleId(id: string): string {
  return id.replaceAll("\\", "/");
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
 * those views was meant to avoid. Left unlisted, Rolldown's shared-chunk pass
 * puts glyphs used by both graphs in a common chunk and lazy-only glyphs inside
 * the view chunk that needs them.
 *
 * Each icon is its own module, so this does not fragment the build the way an
 * unsplit monolithic package would: an icon is placed with its importers.
 */
export function gitpulseManualChunk(id: string): string | undefined {
  const normalized = normalizeModuleId(id);
  if (!normalized.includes("/node_modules/")) return undefined;
  if (normalized.includes("/node_modules/@xterm/addon-")) return "vendor-xterm-addons";
  if (normalized.includes("/node_modules/@xterm/")) return "vendor-xterm";
  if (normalized.includes("/node_modules/@lucide/svelte/")) return undefined;
  if (normalized.includes("/node_modules/svelte/")) return "vendor-svelte";
  if (normalized.includes("/node_modules/@tauri-apps/")) return "vendor-tauri";
  return "vendor";
}

/**
 * Rolldown `output.codeSplitting` configuration:
 * - Preserves independent vendor runtime chunks (`vendor-xterm-addons`,
 *   `vendor-xterm`, `vendor-svelte`, `vendor-tauri`, `vendor`) while keeping
 *   `@lucide/svelte` out of any unconditional vendor chunk so lazy-only icons
 *   never hoist into startup.
 * - Consolidates shared `$initial` modules (statically reachable from `index.html`
 *   or `status.html` and shared across chunks) into `startup-shared`, eliminating
 *   dozens of sub-1 KB preloaded micro-chunks without ever pulling lazy-only
 *   views or lazy-only icons into startup.
 */
export const gitpulseCodeSplitting = {
  minSize: 4_096,
  groups: [
    {
      name: "vendor-xterm-addons",
      priority: 50,
      test: (id: string) => normalizeModuleId(id).includes("/node_modules/@xterm/addon-"),
    },
    {
      name: "vendor-xterm",
      priority: 45,
      test: (id: string) => normalizeModuleId(id).includes("/node_modules/@xterm/"),
    },
    {
      name: "vendor-svelte",
      priority: 40,
      test: (id: string) => {
        const normalized = normalizeModuleId(id);
        return (
          normalized.includes("/node_modules/svelte/") ||
          normalized.includes("rolldown:runtime") ||
          normalized.includes("rolldown/runtime")
        );
      },
    },
    {
      name: "vendor-tauri",
      priority: 35,
      test: (id: string) => normalizeModuleId(id).includes("/node_modules/@tauri-apps/"),
    },
    {
      name: "vendor",
      priority: 30,
      test: (id: string) => {
        const normalized = normalizeModuleId(id);
        return (
          normalized.includes("/node_modules/") &&
          !normalized.includes("/node_modules/@lucide/svelte/") &&
          !normalized.includes("/node_modules/@xterm/") &&
          !normalized.includes("/node_modules/svelte/") &&
          !normalized.includes("/node_modules/@tauri-apps/")
        );
      },
    },
    {
      name: "startup-shared",
      priority: 20,
      tags: ["$initial"] as ["$initial"],
      minSize: 0,
      includeDependenciesRecursively: false,
      test: (id: string) => {
        const normalized = normalizeModuleId(id);
        return (
          ((normalized.includes("/src/lib/") || normalized.includes("/scripts/fixtures/")) &&
            !normalized.includes("/src/lib/components/") &&
            !/\/src\/lib\/desktop\/(StatusApp\.svelte|StatusPopover\.svelte|statusConnection\.ts|statusResize\.ts|menuState\.ts|menuContract\.ts|menuStateStore\.ts|menuSync\.ts)$/.test(
              normalized,
            )) ||
          normalized.includes("/node_modules/@lucide/svelte/")
        );
      },
    },
  ],
};

export interface StartupPreloadSummary {
  files: Array<{ fileName: string; bytes: number }>;
  totalBytes: number;
  chunkCount: number;
}

/**
 * Parses `index.html` in the emitted bundle to compute the exact set of startup
 * JS chunks (`<script src="...">` and `<link rel="modulepreload" href="...">`)
 * and their total UTF-8 byte size.
 */
export function analyzeStartupPreload(
  bundle: Record<string, { type: string; fileName: string; code?: string; source?: string | Uint8Array }>,
): StartupPreloadSummary | null {
  const indexAsset = Object.values(bundle).find(
    (output) => output.type === "asset" && output.fileName === "index.html",
  );
  if (!indexAsset || indexAsset.source === undefined) return null;

  const html =
    typeof indexAsset.source === "string"
      ? indexAsset.source
      : Buffer.from(indexAsset.source).toString("utf8");

  const referenced = new Set<string>();
  const scriptRe = /<script\b[^>]*\bsrc=["']([^"']+\.js)["'][^>]*>/gi;
  for (const match of html.matchAll(scriptRe)) {
    referenced.add(match[1].replace(/^\.?\//, ""));
  }
  const preloadRe = /<link\b[^>]*\brel=["']modulepreload["'][^>]*>/gi;
  for (const match of html.matchAll(preloadRe)) {
    const hrefMatch = match[0].match(/\bhref=["']([^"']+\.js)["']/i);
    if (hrefMatch) referenced.add(hrefMatch[1].replace(/^\.?\//, ""));
  }

  const files: Array<{ fileName: string; bytes: number }> = [];
  let totalBytes = 0;
  for (const fileName of referenced) {
    const chunk = bundle[fileName];
    if (chunk && chunk.type === "chunk" && typeof chunk.code === "string") {
      const bytes = Buffer.byteLength(chunk.code, "utf8");
      files.push({ fileName, bytes });
      totalBytes += bytes;
    }
  }
  files.sort((a, b) => b.bytes - a.bytes);
  return { files, totalBytes, chunkCount: files.length };
}

/**
 * Fail the build if later imports silently recreate the monolithic bundle or
 * blow past the startup preload byte / chunk-count budgets.
 *
 * Runs with `enforce: "post"` and a post-ordered `generateBundle` hook so it
 * observes final chunk bytes AFTER `vite:build-import-analysis` injects
 * `__vite__mapDeps` and `vite:build-html` emits `index.html`.
 */
export function gitpulseBundleBudget(limits?: {
  maxChunkBytes?: number;
  maxStartupBytes?: number;
  maxStartupChunks?: number;
}): Plugin {
  const maxChunkBytes = limits?.maxChunkBytes ?? MAX_PRODUCTION_CHUNK_BYTES;
  const maxStartupBytes = limits?.maxStartupBytes ?? MAX_STARTUP_JS_BYTES;
  const maxStartupChunks = limits?.maxStartupChunks ?? MAX_STARTUP_CHUNK_COUNT;

  return {
    name: "gitpulse-bundle-budget",
    apply: "build",
    enforce: "post",
    generateBundle: {
      order: "post",
      handler(_options, bundle) {
        for (const output of Object.values(bundle)) {
          if (output.type !== "chunk") continue;
          const bytes = Buffer.byteLength(output.code, "utf8");
          if (bytes > maxChunkBytes) {
            this.error(
              `production chunk ${output.fileName} is ${bytes} bytes; ` +
                `the GitPulse limit is ${maxChunkBytes} bytes`,
            );
          }
        }

        const startup = analyzeStartupPreload(bundle);
        if (startup) {
          const breakdown = startup.files.map((f) => `${f.fileName} (${f.bytes}B)`).join(", ");
          if (startup.totalBytes > maxStartupBytes) {
            this.error(
              `startup preloaded JS is ${startup.totalBytes} bytes across ${startup.chunkCount} chunks; ` +
                `the GitPulse limit is ${maxStartupBytes} bytes [${breakdown}]`,
            );
          }
          if (startup.chunkCount > maxStartupChunks) {
            this.error(
              `startup preloads ${startup.chunkCount} JS chunks; ` +
                `the GitPulse limit is ${maxStartupChunks} chunks [${breakdown}]`,
            );
          }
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
