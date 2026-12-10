#!/usr/bin/env node
/**
 * Automated WCAG 2.2 SC 1.4.3 color-contrast regression gate using Playwright + axe-core.
 *
 * Boots Vite against `vite.harness.config.ts`, visits the harness views in default dark,
 * default light, high-contrast dark (`data-contrast="more"`), high-contrast light, and
 * OS `prefers-contrast: more`, injects `axe-core`, and fails non-zero on any
 * `color-contrast` violation.
 *
 * Usage:
 *   node scripts/axe-contrast-check.mjs
 *   node scripts/axe-contrast-check.mjs --routes overview,devmap,conflicts,reflog
 */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";
import { chromeBinary } from "./browser-regressions.mjs";

function resolveChromeExecutable() {
  const candidate = chromeBinary();
  if (path.isAbsolute(candidate) && existsSync(candidate)) return candidate;
  const whichCmd = process.platform === "win32" ? "where" : "which";
  const resolved = spawnSync(whichCmd, [candidate], { encoding: "utf8" });
  if (resolved.status === 0 && resolved.stdout.trim()) {
    return resolved.stdout.trim().split(/\r?\n/)[0];
  }
  if (existsSync("/usr/bin/google-chrome")) return "/usr/bin/google-chrome";
  return candidate;
}

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const require = createRequire(import.meta.url);

export const DEFAULT_CONTRAST_ROUTES = Object.freeze([
  "overview",
  "agents",
  "devmap",
  "conflicts",
  "reflog",
  "diff",
  "branches",
  "blame",
  "coverage",
  "health",
  "hygiene",
  "palette",
  "pull-requests",
  "search",
  "settings",
  "appearance",
  "tasks",
  "fleet",
]);

/** @param {string[]} argv */
function parseRoutes(argv) {
  const idx = argv.indexOf("--routes");
  if (idx === -1 || !argv[idx + 1]) return [...DEFAULT_CONTRAST_ROUTES];
  return argv[idx + 1].split(",").map((s) => s.trim()).filter(Boolean);
}

/**
 * `playwright-core` is installed ephemerally in CI (`npm install --no-save`), so
 * the repository has no type declarations for it; pages are typed loosely.
 * @typedef {any} PlaywrightPage
 */

/** @param {PlaywrightPage} page */
async function waitForHarnessReady(page) {
  // Prefer waiting for the harness script to finish (`data-gp-result`) so it
  // does not mutate theme/DOM while axe is scanning; fall back to #app content.
  await page.waitForFunction(
    () => document.documentElement.hasAttribute("data-gp-result"),
    { timeout: 6_000 },
  ).catch(async () => {
    await page.waitForFunction(
      () => {
        const app = document.getElementById("app") || document.getElementById("preview");
        return Boolean(app && app.children.length > 0 && app.textContent && app.textContent.trim().length > 0);
      },
      { timeout: 4_000 },
    ).catch(() => {});
  });
  await page.waitForTimeout(150);
}

/**
 * @param {PlaywrightPage} page
 * @param {{ theme: string, contrast: string }} mode
 */
async function setPageMode(page, { theme, contrast }) {
  await page.emulateMedia({
    colorScheme: theme,
    reducedMotion: "reduce",
  });
  await page.evaluate(
    /** @param {{ nextTheme: string, nextContrast: string }} args */
    ({ nextTheme, nextContrast }) => {
      const root = document.documentElement;
      root.classList.toggle("dark", nextTheme === "dark");
      root.classList.toggle("light", nextTheme === "light");
      if (nextContrast === "more") {
        root.setAttribute("data-contrast", "more");
      } else {
        root.removeAttribute("data-contrast");
      }
    },
    { nextTheme: theme, nextContrast: contrast },
  );
  await page.waitForTimeout(100);
}

/**
 * @param {PlaywrightPage} page
 * @param {string} axeSource
 */
async function runAxeContrast(page, axeSource) {
  await page.evaluate((/** @type {string} */ src) => {
    if (!(/** @type {any} */ (window)).axe) {
      // eslint-disable-next-line no-eval
      (0, eval)(src);
    }
  }, axeSource);
  return page.evaluate(async () => {
    // Exclude the harness's own floating #result debug banner from app contrast checks.
    const result = await (/** @type {any} */ (window)).axe.run(
      { exclude: [["#result"]] },
      { runOnly: { type: "rule", values: ["color-contrast"] } },
    );
    return result.violations.map((/** @type {any} */ v) => ({
      id: v.id,
      impact: v.impact,
      nodes: v.nodes.map((/** @type {any} */ n) => ({
        target: n.target,
        html: n.html.slice(0, 200),
        failureSummary: n.failureSummary,
      })),
    }));
  });
}

async function main() {
  const routes = parseRoutes(process.argv.slice(2));
  // Resolved at runtime only: see the PlaywrightPage note above.
  const playwrightModule = "playwright-core";
  const { chromium } = require(playwrightModule);
  const axePath = require.resolve("axe-core/axe.min.js");
  const axeSource = readFileSync(axePath, "utf8");

  const server = await createServer({
    configFile: path.join(REPO_ROOT, "vite.harness.config.ts"),
    root: REPO_ROOT,
    logLevel: "error",
    server: { host: "127.0.0.1", port: 0 },
  });
  await server.listen();
  const address = server.httpServer?.address();
  if (!address || typeof address === "string") {
    await server.close();
    throw new Error("Could not resolve Vite server port");
  }
  const baseUrl = `http://127.0.0.1:${address.port}`;

  const browser = await chromium.launch({
    executablePath: resolveChromeExecutable(),
    headless: true,
    args: ["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"],
  });

  const failures = [];
  const modes = [
    { name: "dark", theme: "dark", contrast: "standard" },
    { name: "light", theme: "light", contrast: "standard" },
    { name: "dark-high-contrast", theme: "dark", contrast: "more" },
    { name: "light-high-contrast", theme: "light", contrast: "more" },
  ];

  try {
    const concurrency = Math.min(3, routes.length);
    const queue = [...routes];
    async function worker() {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 820 },
        reducedMotion: "reduce",
      });
      await context.addInitScript(() => {
        try {
          localStorage.clear();
        } catch {
          // ignore
        }
      });
      const page = await context.newPage();
      try {
        while (queue.length > 0) {
          const route = queue.shift();
          if (!route) break;
          const url = `${baseUrl}/harness/${route}.html`;
          await page.goto(url, { waitUntil: "domcontentloaded", timeout: 30_000 });
          await waitForHarnessReady(page);

          for (const mode of modes) {
            await setPageMode(page, mode);
            const violations = await runAxeContrast(page, axeSource);
            const nodeCount = violations.reduce((/** @type {number} */ sum, /** @type {any} */ v) => sum + v.nodes.length, 0);
            if (nodeCount > 0) {
              failures.push({ route, mode: mode.name, violations });
              console.error(`FAIL ${route} [${mode.name}]: ${nodeCount} color-contrast violation(s)`);
              for (const v of violations) {
                for (const n of v.nodes) {
                  console.error(`  - ${n.target.join(" ")}: ${n.failureSummary?.replace(/\s+/g, " ")}`);
                }
              }
            } else {
              console.log(`PASS ${route} [${mode.name}]: 0 color-contrast violations`);
            }
          }
        }
      } finally {
        await context.close();
      }
    }
    await Promise.all(Array.from({ length: concurrency }, () => worker()));

    // Also verify OS prefers-contrast: more emulation applies high-contrast tokens automatically.
    const hcContext = await browser.newContext({
      viewport: { width: 1280, height: 820 },
      contrast: "more",
      reducedMotion: "reduce",
    });
    const hcPage = await hcContext.newPage();
    await hcPage.goto(`${baseUrl}/harness/appearance.html`, { waitUntil: "domcontentloaded", timeout: 30_000 });
    await waitForHarnessReady(hcPage);
    const mutedUnderOs = await hcPage.evaluate(() =>
      getComputedStyle(document.documentElement).getPropertyValue("--c-text-muted").trim(),
    );
    if (mutedUnderOs !== "194 203 226" && mutedUnderOs !== "54 61 84") {
      failures.push({
        route: "appearance",
        mode: "os-prefers-contrast-more",
        violations: [{ id: "prefers-contrast-more", impact: "serious", nodes: [{ target: ["html"], html: `muted=${mutedUnderOs}`, failureSummary: "Expected elevated high-contrast --c-text-muted token under prefers-contrast: more" }] }],
      });
      console.error(`FAIL appearance [os-prefers-contrast-more]: --c-text-muted was "${mutedUnderOs}"`);
    } else {
      console.log(`PASS appearance [os-prefers-contrast-more]: --c-text-muted=${mutedUnderOs}`);
    }
    await hcContext.close();
  } finally {
    await browser.close();
    await server.close();
  }

  if (failures.length > 0) {
    console.error(`\nContrast audit failed with ${failures.length} failing route/mode check(s).`);
    process.exit(1);
  }
  console.log(`\nContrast audit passed across ${routes.length} routes x ${modes.length} modes + OS prefers-contrast: more.`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
