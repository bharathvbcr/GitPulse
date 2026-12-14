#!/usr/bin/env node
/**
 * Exports a canonical, versioned product manifest for Waylode from live
 * repository sources so documentation and external sites (e.g. Portfolio-VBCR)
 * stay in sync without hardcoding release tags or capability counts.
 *
 * Usage:
 *   node scripts/export-product-manifest.mjs
 *   node scripts/export-product-manifest.mjs --check
 *   node scripts/export-product-manifest.mjs --sync-portfolio ../Portfolio-VBCR
 *   node scripts/export-product-manifest.mjs --sync-portfolio ../Portfolio-VBCR --check
 *   node scripts/export-product-manifest.mjs --stdout
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseRegisteredHandlers } from "./check-ipc-contract.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_MANIFEST_PATH = path.join(REPO_ROOT, "docs", "product-manifest.json");
const REPO_SLUG = "bharathvbcr/GitPulse";

/**
 * @typedef {{
 *   schemaVersion: number;
 *   product: string;
 *   repo: string;
 *   version: string;
 *   releaseTag: string;
 *   releaseUrl: string;
 *   mcp: {
 *     totalTools: number;
 *     waylodeTools: number;
 *     devmapTools: number;
 *     codeintelTools: number;
 *     prompts: number;
 *     resourceTemplates: number;
 *     serverResources: number;
 *   };
 *   ipc: {
 *     registeredHandlers: number;
 *   };
 *   onboarding: {
 *     walkthroughSteps: number;
 *     stepIds: string[];
 *   };
 *   permissionsPanel: {
 *     shipped: boolean;
 *     component: string;
 *     docs: string;
 *   };
 * }} ProductManifest
 */

/**
 * Extracts a Rust `const <NAME>: &[...] = &[ ... ];` slice body and counts
 * occurrences of `<StructName> {`.
 *
 * @param {string} source
 * @param {string} constName
 * @param {string} structName
 * @returns {number}
 */
export function countRustConstEntries(source, constName, structName) {
  const pattern = new RegExp(`const\\s+${constName}\\s*:\\s*&\\[[^\\]]+\\]\\s*=\\s*&\\[([\\s\\S]*?)\\n\\];`);
  const match = source.match(pattern);
  if (!match) {
    throw new Error(`Could not locate Rust const ${constName} slice`);
  }
  const entryPattern = new RegExp(`\\b${structName}\\s*\\{`, "g");
  return [...match[1].matchAll(entryPattern)].length;
}

/**
 * Extracts string literal step IDs from `export const TOUR_STEPS = [...] as const;`.
 *
 * @param {string} source
 * @returns {string[]}
 */
export function parseTourStepIds(source) {
  const match = source.match(/export\s+const\s+TOUR_STEPS\s*=\s*\[([\s\S]*?)\]\s*as\s+const\s*;/);
  if (!match) {
    throw new Error("Could not locate TOUR_STEPS array in src/lib/tools/productTour.ts");
  }
  const ids = [...match[1].matchAll(/["']([^"']+)["']/g)].map((m) => m[1]);
  if (ids.length === 0) {
    throw new Error("TOUR_STEPS array in src/lib/tools/productTour.ts is empty");
  }
  return ids;
}

/**
 * Collects the live Waylode product manifest from repository sources.
 *
 * @param {string} [repoRoot]
 * @returns {ProductManifest}
 */
export function collectProductManifest(repoRoot = REPO_ROOT) {
  const pkgPath = path.join(repoRoot, "package.json");
  const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
  if (typeof pkg.version !== "string" || !pkg.version.trim()) {
    throw new Error(`Missing version in ${pkgPath}`);
  }
  const version = pkg.version.trim();
  const releaseTag = `v${version}`;

  const schemaSnapshotPath = path.join(
    repoRoot,
    "src-tauri",
    "src",
    "mcp",
    "tool_input_schemas.snapshot.json",
  );
  /** @type {Record<string, unknown>} */
  const toolSchemas = JSON.parse(readFileSync(schemaSnapshotPath, "utf8"));
  const toolNames = Object.keys(toolSchemas);
  const waylodeTools = toolNames.filter((name) => name.startsWith("waylode_")).length;
  const devmapTools = toolNames.filter((name) => name.startsWith("devmap_")).length;
  const codeintelTools = toolNames.filter((name) => name.startsWith("waylode_codeintel_")).length;

  const promptsSource = readFileSync(
    path.join(repoRoot, "src-tauri", "src", "mcp", "prompts.rs"),
    "utf8",
  );
  const prompts = countRustConstEntries(promptsSource, "CATALOG", "Prompt");

  const resourcesSource = readFileSync(
    path.join(repoRoot, "src-tauri", "src", "mcp", "resources.rs"),
    "utf8",
  );
  const resourceTemplates = countRustConstEntries(resourcesSource, "FACETS", "Facet");
  const serverResources = countRustConstEntries(resourcesSource, "SERVER_DOCS", "Facet");

  const libRsSource = readFileSync(path.join(repoRoot, "src-tauri", "src", "lib.rs"), "utf8");
  const parsedHandlers = parseRegisteredHandlers(libRsSource);
  if (parsedHandlers.errors.length > 0) {
    throw new Error(`IPC handler parse errors: ${parsedHandlers.errors.join("; ")}`);
  }
  const registeredHandlers = parsedHandlers.handlers.size;

  const tourSource = readFileSync(
    path.join(repoRoot, "src", "lib", "tools", "productTour.ts"),
    "utf8",
  );
  const stepIds = parseTourStepIds(tourSource);

  const permissionsComponent = "src/lib/components/PermissionsSettings.svelte";
  const permissionsDocs = "docs/ONBOARDING.md";
  const permissionsShipped =
    existsSync(path.join(repoRoot, permissionsComponent)) &&
    existsSync(path.join(repoRoot, permissionsDocs));

  return {
    schemaVersion: 1,
    product: "Waylode",
    repo: REPO_SLUG,
    version,
    releaseTag,
    releaseUrl: `https://github.com/${REPO_SLUG}/releases/tag/${releaseTag}`,
    mcp: {
      totalTools: toolNames.length,
      waylodeTools,
      devmapTools,
      codeintelTools,
      prompts,
      resourceTemplates,
      serverResources,
    },
    ipc: {
      registeredHandlers,
    },
    onboarding: {
      walkthroughSteps: stepIds.length,
      stepIds,
    },
    permissionsPanel: {
      shipped: permissionsShipped,
      component: permissionsComponent,
      docs: permissionsDocs,
    },
  };
}

/**
 * Formats the manifest as canonical pretty-printed JSON with a trailing newline.
 *
 * @param {ProductManifest} manifest
 * @returns {string}
 */
export function formatManifestJson(manifest) {
  return `${JSON.stringify(manifest, null, 2)}\n`;
}

/**
 * Renders the deterministic ES module consumed by Portfolio-VBCR.
 *
 * @param {ProductManifest} manifest
 * @returns {string}
 */
export function renderPortfolioModule(manifest) {
  const json = JSON.stringify(manifest, null, 2);
  return [
    "// AUTO-GENERATED by GitPulse/scripts/export-product-manifest.mjs — do not hand-edit.",
    "// Regenerate from a sibling GitPulse checkout via:",
    "//   node scripts/export-product-manifest.mjs --sync-portfolio ../Portfolio-VBCR",
    "",
    `export const WAYLODE_MANIFEST = Object.freeze(${json});`,
    "",
    "export default WAYLODE_MANIFEST;",
    "",
  ].join("\n");
}

/**
 * @param {string[]} argv
 */
function parseArgs(argv) {
  let check = false;
  let stdout = false;
  /** @type {string | null} */
  let syncPortfolio = null;
  let outputPath = DEFAULT_MANIFEST_PATH;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--check") {
      check = true;
    } else if (arg === "--stdout") {
      stdout = true;
    } else if (arg === "--sync-portfolio") {
      const next = argv[i + 1];
      if (!next) throw new Error("--sync-portfolio requires a directory path");
      syncPortfolio = path.resolve(next);
      i += 1;
    } else if (arg === "--out") {
      const next = argv[i + 1];
      if (!next) throw new Error("--out requires a file path");
      outputPath = path.resolve(next);
      i += 1;
    } else if (arg === "-h" || arg === "--help") {
      console.log(
        "Usage: node scripts/export-product-manifest.mjs [--check] [--stdout] [--out <path>] [--sync-portfolio <dir>]",
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  return { check, stdout, syncPortfolio, outputPath };
}

function main() {
  const { check, stdout, syncPortfolio, outputPath } = parseArgs(process.argv.slice(2));
  const manifest = collectProductManifest(REPO_ROOT);
  const expectedJson = formatManifestJson(manifest);

  if (stdout) {
    process.stdout.write(expectedJson);
    return;
  }

  let drifted = false;

  if (check) {
    const current = existsSync(outputPath) ? readFileSync(outputPath, "utf8") : null;
    if (current !== expectedJson) {
      console.error(
        `Product manifest out of date: ${path.relative(REPO_ROOT, outputPath)}. Run: bun run export:product-manifest`,
      );
      drifted = true;
    }
  } else {
    mkdirSync(path.dirname(outputPath), { recursive: true });
    writeFileSync(outputPath, expectedJson, "utf8");
    console.log(`Wrote ${path.relative(REPO_ROOT, outputPath)} (${manifest.releaseTag})`);
  }

  if (syncPortfolio) {
    const targetFile = path.join(syncPortfolio, "src", "data", "waylodeManifest.js");
    const expectedModule = renderPortfolioModule(manifest);
    if (check) {
      const currentModule = existsSync(targetFile) ? readFileSync(targetFile, "utf8") : null;
      if (currentModule !== expectedModule) {
        console.error(`Portfolio manifest out of date: ${targetFile}`);
        drifted = true;
      }
    } else {
      mkdirSync(path.dirname(targetFile), { recursive: true });
      writeFileSync(targetFile, expectedModule, "utf8");
      console.log(`Synced ${targetFile} (${manifest.releaseTag})`);
    }
  }

  if (drifted) {
    process.exit(1);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
