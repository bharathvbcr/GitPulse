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
 * those views was meant to avoid. Left unlisted, Rolldown's own shared-chunk pass
 * puts glyphs used by both graphs in a common chunk and lazy-only glyphs inside
 * the view chunk that needs them.
 *
 * Each icon is its own module, so this does not fragment the build the way an
 * unsplit monolithic package would: an icon is placed with its importers.
 */
function normalizeModuleId(id: string): string {
  return id.replaceAll("\\", "/");
}

export const GITPULSE_CODE_SPLITTING_MIN_SIZE = 2_048;

export const GITPULSE_VENDOR_GROUPS = [
  {
    name: "vendor-xterm-addons",
    priority: 50,
    minSize: 0,
    test: (id: string) => normalizeModuleId(id).includes("/node_modules/@xterm/addon-"),
  },
  {
    name: "vendor-xterm",
    priority: 40,
    minSize: 0,
    test: (id: string) => normalizeModuleId(id).includes("/node_modules/@xterm/"),
  },
  {
    name: "vendor-svelte",
    priority: 30,
    minSize: 0,
    test: (id: string) => normalizeModuleId(id).includes("/node_modules/svelte/"),
  },
  {
    name: "vendor-tauri",
    priority: 20,
    minSize: 0,
    test: (id: string) => normalizeModuleId(id).includes("/node_modules/@tauri-apps/"),
  },
  {
    name: "vendor",
    priority: 10,
    minSize: 0,
    test: (id: string) => {
      const normalized = normalizeModuleId(id);
      return (
        normalized.includes("/node_modules/") &&
        !normalized.includes("/node_modules/@lucide/svelte/")
      );
    },
  },
] as const;

export const GITPULSE_APP_SHARED_GROUPS = [
  {
    name: "app-stores",
    priority: 6,
    minSize: GITPULSE_CODE_SPLITTING_MIN_SIZE,
    test: (id: string) => {
      const normalized = normalizeModuleId(id);
      return (
        normalized.includes("/src/lib/stores/repoStore.ts") ||
        normalized.includes("/src/lib/stores/interfaceStore.ts") ||
        normalized.includes("/src/lib/stores/graphStore.ts") ||
        normalized.includes("/src/lib/stores/keymapStore.ts") ||
        normalized.includes("/src/lib/repos/") ||
        normalized.includes("/src/lib/diagnostics/")
      );
    },
  },
  {
    name: "app-runtime",
    priority: 5,
    minSize: GITPULSE_CODE_SPLITTING_MIN_SIZE,
    test: (id: string) => {
      const normalized = normalizeModuleId(id);
      return (
        normalized.includes("/src/lib/agents/plane.ts") ||
        normalized.includes("/src/lib/terminal/links.ts") ||
        normalized.includes("/src/lib/terminal/tabs.ts") ||
        normalized.includes("/src/lib/terminal/gpuRenderer.ts") ||
        normalized.includes("/src/lib/desktop/menuState") ||
        normalized.includes("/src/lib/desktop/nativeShell") ||
        normalized.includes("/src/lib/diff/conflictSession.ts") ||
        normalized.includes("/src/lib/metrics/") ||
        normalized.includes("/src/lib/ui/platformCopy.ts") ||
        normalized.includes("/src/lib/work/projection.ts") ||
        normalized.includes("/src/lib/workbench/taskSessions.ts") ||
        normalized.includes("/src/lib/components/LanguageLogo.svelte") ||
        normalized.includes("/src/lib/components/HarnessBadge.svelte") ||
        normalized.includes("/src/lib/components/Skeleton.svelte")
      );
    },
  },
] as const;

export function gitpulseManualChunk(id: string): string | undefined {
  for (const group of GITPULSE_VENDOR_GROUPS) {
    if (group.test(id)) return group.name;
  }
  return undefined;
}

/**
 * Fail the build if later imports silently recreate the monolithic bundle.
 *
 * Runs in the `post` phase so it measures final emitted chunk bytes AFTER
 * Vite 8's `vite:build-import-analysis` injects `__vite__mapDeps`.
 */
export function gitpulseBundleBudget(): Plugin {
  return {
    name: "gitpulse-bundle-budget",
    apply: "build",
    generateBundle: {
      order: "post",
      handler(_options, bundle) {
        for (const output of Object.values(bundle)) {
          if (output.type !== "chunk") continue;
          const bytes = Buffer.byteLength(output.code, "utf8");
          if (bytes > MAX_PRODUCTION_CHUNK_BYTES) {
            this.error(
              `production chunk ${output.fileName} is ${bytes} bytes; ` +
                `the GitPulse limit is ${MAX_PRODUCTION_CHUNK_BYTES} bytes`,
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
        codeSplitting: {
          minSize: GITPULSE_CODE_SPLITTING_MIN_SIZE,
          groups: [...GITPULSE_VENDOR_GROUPS, ...GITPULSE_APP_SHARED_GROUPS],
        },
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
