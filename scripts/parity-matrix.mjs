#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Validates `docs/parity/data/*.json` and renders `docs/parity/MATRIX.md`, plus the
 * shorter tables listed under `summaries` in `criteria.json` (docs/WHY_WAYLODE.md).
 *
 * The matrix has one rule: a cell states what a dated source says, or it says
 * `unverified`. This script is what holds that rule, so a cell cannot be filled
 * in from memory:
 *
 *   - `yes`, `partial`, `no` and `na` need at least one source.
 *   - `no` needs `basis: "stated"` or `basis: "structural"`. Not finding a
 *     feature in the docs is `unverified`, never `no`.
 *   - A performance cell accepts only a reproduced run (`kind: "run"`), never a
 *     vendor's own claim.
 *   - Only Waylode may cite this repository, and the path must exist.
 *   - A shorter table may leave rows out, but never one where Waylode is behind a
 *     product in it: `renderSummary` adds those itself.
 *   - A Waylode cell that rests on work in no published release says
 *     `unreleased: true` and is drawn with a dagger, because every other product
 *     is judged on what it ships.
 *
 * Usage:
 *   node scripts/parity-matrix.mjs                 # regenerate the tables
 *   node scripts/parity-matrix.mjs --check         # fail on invalid data, owners or drift
 *   node scripts/parity-matrix.mjs --coverage      # print verified/unverified cell counts
 *   node scripts/parity-matrix.mjs --stale [days]  # list web sources due a re-check
 *   node scripts/parity-matrix.mjs --verify-quotes [product]
 *                                                  # fetch each source, look for its quote
 *
 * `--check` and `--coverage` never look at the clock or the network, so an unchanged commit
 * cannot start failing. `--stale` and `--verify-quotes` do, and are run by hand
 * or by the monthly re-check.
 */

import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const STATUSES = ["yes", "partial", "no", "na", "unverified"];
export const OWNER_STATUSES = ["assigned", "handed_over", "unassigned"];
const SYMBOLS = { yes: "✅", partial: "◐", no: "❌", na: "n/a", unverified: "?" };
const DEFAULT_STALE_DAYS = 31;
const DAY_MS = 86_400_000;

/** @param {string} root */
export function loadOwners(root = REPO_ROOT) {
  const file = path.join(root, "docs", "parity", "owners.json");
  if (!existsSync(file)) return undefined;
  return JSON.parse(readFileSync(file, "utf8"));
}

/** @param {string} root */
export function loadMatrix(root = REPO_ROOT) {
  const dir = path.join(root, "docs", "parity");
  const criteria = JSON.parse(readFileSync(path.join(dir, "criteria.json"), "utf8"));
  /** @type {Record<string, any>} */
  const products = {};
  for (const file of readdirSync(path.join(dir, "data")).sort()) {
    if (!file.endsWith(".json")) continue;
    products[file.slice(0, -5)] = JSON.parse(readFileSync(path.join(dir, "data", file), "utf8"));
  }
  const owners = loadOwners(root);
  return owners === undefined ? { criteria, products } : { criteria, products, owners };
}

/** @param {unknown} value */
function isDate(value) {
  if (typeof value !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(value)) return false;
  const parsed = new Date(`${value}T00:00:00Z`);
  return !Number.isNaN(parsed.getTime()) && parsed.toISOString().slice(0, 10) === value;
}

/**
 * Validates `docs/parity/owners.json` against the area list in `criteria.json`.
 * @param {any} owners
 * @param {any} criteria
 * @returns {string[]}
 */
export function validateOwners(owners, criteria) {
  /** @type {string[]} */
  const problems = [];
  if (!owners || typeof owners !== "object") return ["owners.json: must be a JSON object"];
  if (owners.schema !== 1) problems.push(`owners.json: unsupported schema '${owners.schema}'`);
  if (!isDate(owners.updated)) problems.push("owners.json: updated is not a YYYY-MM-DD date");
  const areas = owners.areas;
  if (!areas || typeof areas !== "object" || Array.isArray(areas)) {
    problems.push("owners.json: areas must be an object keyed by criteria area id");
    return problems;
  }
  const areaIds = new Set((criteria?.areas ?? []).map((/** @type {any} */ a) => a.id));
  for (const id of areaIds) {
    if (!Object.hasOwn(areas, id)) problems.push(`owners.json: missing area '${id}'`);
  }
  for (const [id, entry] of Object.entries(areas)) {
    const at = `owners.json: area '${id}'`;
    if (!areaIds.has(id)) problems.push(`${at} is not listed in criteria.json`);
    if (!entry || typeof entry !== "object") {
      problems.push(`${at} must be an object`);
      continue;
    }
    if (typeof entry.loopName !== "string" || !entry.loopName.trim()) {
      problems.push(`${at} needs a non-empty loopName`);
    }
    if (entry.loopId !== null && (typeof entry.loopId !== "string" || !entry.loopId.trim())) {
      problems.push(`${at} loopId must be a non-empty string or null`);
    }
    if (!OWNER_STATUSES.includes(entry.status)) {
      problems.push(`${at} has unknown status '${entry.status}'`);
    }
    if (entry.handedOverDate !== undefined && !isDate(entry.handedOverDate)) {
      problems.push(`${at} handedOverDate is not a YYYY-MM-DD date`);
    }
    if (entry.gapsSection !== null && entry.gapsSection !== undefined && (typeof entry.gapsSection !== "string" || !entry.gapsSection.trim())) {
      problems.push(`${at} gapsSection must be a non-empty string or null`);
    }
  }
  return problems;
}

/**
 * Returns every problem found; an empty list means the data is valid.
 * @param {{ criteria: any, products: Record<string, any>, owners?: any }} matrix
 * @param {(relative: string) => boolean} [pathExists]
 */
export function validateMatrix(matrix, pathExists = (p) => existsSync(path.join(REPO_ROOT, p))) {
  /** @type {string[]} */
  const problems = [];
  const { criteria, products, owners } = matrix;
  if (owners !== undefined) problems.push(...validateOwners(owners, criteria));
  const all = criteria.areas.flatMap((/** @type {any} */ a) => a.criteria);
  const ids = new Set(all.map((/** @type {any} */ c) => c.id));
  if (ids.size !== all.length) problems.push("criteria.json: duplicate criterion id");

  const listed = [...criteria.groups.flatMap((/** @type {any} */ g) => g.products)];
  for (const id of listed) if (!products[id]) problems.push(`${id}: listed in criteria.json but has no data file`);
  for (const id of Object.keys(products)) if (!listed.includes(id)) problems.push(`${id}: data file not listed in criteria.json`);

  for (const summary of criteria.summaries ?? []) {
    const at = `criteria.json: summary '${summary.marker}'`;
    if (!criteria.groups.some((/** @type {any} */ g) => g.title === summary.group)) problems.push(`${at}: unknown group '${summary.group}'`);
    for (const key of summary.criteria) if (!ids.has(key)) problems.push(`${at}: unknown criterion '${key}'`);
  }

  for (const [id, product] of Object.entries(products)) {
    const sources = product.sources ?? {};
    const used = new Set();
    if (product.id !== id) problems.push(`${id}: id is '${product.id}', expected the file name`);
    if (!product.name || !product.version) problems.push(`${id}: name and version are required`);
    if (!isDate(product.checked)) problems.push(`${id}: checked is not a YYYY-MM-DD date`);

    for (const [key, source] of Object.entries(sources)) {
      const at = `${id}: source '${key}'`;
      if (!isDate(source.checked)) problems.push(`${at} has no valid checked date`);
      else if (isDate(product.checked) && source.checked > product.checked) problems.push(`${at} was checked after the file's own checked date`);
      if (source.kind === "web") {
        let protocol = "";
        try {
          protocol = new URL(source.url).protocol;
        } catch {
          // Reported below.
        }
        if (protocol !== "https:") problems.push(`${at} needs an https url`);
      } else if (source.kind === "repo" || source.kind === "run") {
        const rel = String(source.path ?? "");
        if (!rel || path.isAbsolute(rel) || rel.split(/[\\/]/).includes("..")) problems.push(`${at} needs a path inside this repository`);
        else if (!pathExists(rel)) problems.push(`${at} points at a missing file: ${rel}`);
        if (source.kind === "repo" && id !== "waylode") problems.push(`${at}: only Waylode may cite this repository`);
      } else problems.push(`${at} has unknown kind '${source.kind}'`);
    }

    const cells = product.cells ?? {};
    for (const key of Object.keys(cells)) if (!ids.has(key)) problems.push(`${id}.${key}: unknown criterion`);
    for (const criterion of all) {
      const cell = cells[criterion.id];
      const at = `${id}.${criterion.id}`;
      if (!cell) {
        problems.push(`${at}: missing; use status 'unverified' when nothing was found`);
        continue;
      }
      if (!STATUSES.includes(cell.status)) problems.push(`${at}: unknown status '${cell.status}'`);
      const refs = cell.sources ?? [];
      for (const ref of refs) {
        used.add(ref);
        if (!Object.hasOwn(sources, ref)) problems.push(`${at}: cites unknown source '${ref}'`);
      }
      if (cell.status !== "unverified" && refs.length === 0) problems.push(`${at}: '${cell.status}' needs a source`);
      if (cell.status !== "unverified" && !cell.note) problems.push(`${at}: '${cell.status}' needs a note`);
      if (cell.status === "no" && !["stated", "structural"].includes(cell.basis)) {
        problems.push(`${at}: 'no' needs basis 'stated' or 'structural'; a feature not found is 'unverified'`);
      }
      if (cell.unreleased !== undefined && (cell.unreleased !== true || id !== "waylode" || !["yes", "partial"].includes(cell.status))) {
        problems.push(`${at}: 'unreleased' may only be true, on a Waylode 'yes' or 'partial'`);
      }
      if (criterion.evidence === "run" && cell.status !== "unverified" && !(refs.length > 0 && refs.every((/** @type {string} */ r) => sources[r]?.kind === "run"))) {
        problems.push(`${at}: a performance cell needs a reproduced run, not a claim`);
      }
    }
    for (const key of Object.keys(sources)) if (!used.has(key)) problems.push(`${id}: source '${key}' is never cited`);
  }
  return problems;
}

/** @param {string} text */
function escapeCell(text) {
  return text.replaceAll("\\", "\\\\").replaceAll("|", "\\|").replaceAll("<", "&lt;").replace(/\s+/g, " ").trim();
}

/** @param {any} cell */
function symbolOf(cell) {
  return SYMBOLS[/** @type {keyof typeof SYMBOLS} */ (cell.status)] + (cell.unreleased ? "†" : "");
}

/** @param {any} source */
function sourceTarget(source) {
  return source.kind === "web" ? source.url : `../../${source.path.split("/").map(encodeURIComponent).join("/")}`;
}

/** @param {{ criteria: any, products: Record<string, any> }} matrix */
export function renderMatrix({ criteria, products }) {
  const out = [
    "<!-- Generated by `node scripts/parity-matrix.mjs` from docs/parity/data/*.json. Do not edit. -->",
    "",
    "# Parity matrix",
    "",
    "[About this matrix](README.md) · [Gaps and owners](GAPS.md) · [What changed](CHANGES.md)",
    "",
    "✅ yes · ◐ partial (the limit is in the evidence) · ❌ the source rules it out · n/a does not apply · **?** unverified: not found in the pages read, or not measured. A **?** is not a no.",
    "",
    "† on Waylode's `main` branch but in no published release. Every other product is judged on what it ships, so read a † as \"not available yet\" when choosing a tool today.",
    "",
    "## Versions compared",
    "",
    "| Product | Version read | Checked | Verified cells |",
    "| --- | --- | --- | ---: |",
  ];
  const total = criteria.areas.reduce((/** @type {number} */ n, /** @type {any} */ a) => n + a.criteria.length, 0);
  const order = criteria.groups.flatMap((/** @type {any} */ g) => g.products);
  for (const id of new Set(order)) {
    const p = products[id];
    const verified = Object.values(p.cells).filter((c) => c.status !== "unverified").length;
    out.push(`| [${escapeCell(p.name)}](#${id}) | ${escapeCell(p.version)} | ${p.checked} | ${verified} / ${total} |`);
  }
  for (const group of criteria.groups) {
    out.push("", `## ${group.title}`);
    for (const area of criteria.areas) {
      out.push("", `### ${area.title}: ${group.short}`, "");
      out.push(`| Capability | ${group.products.map((/** @type {string} */ id) => escapeCell(products[id].name)).join(" | ")} |`);
      out.push(`| --- |${group.products.map(() => " :---: |").join("")}`);
      for (const c of area.criteria) {
        const row = group.products.map((/** @type {string} */ id) => symbolOf(products[id].cells[c.id]));
        out.push(`| ${escapeCell(c.label)} | ${row.join(" | ")} |`);
      }
    }
  }
  out.push("", "## Evidence", "", "One table per product. Unverified cells are listed by name under it.");
  for (const id of new Set(order)) {
    const p = products[id];
    out.push("", `<a id="${id}"></a>`, "", `### ${p.name}`, "", "| Capability | | Evidence | Source, date checked |", "| --- | :---: | --- | --- |");
    /** @type {string[]} */
    const unverified = [];
    for (const area of criteria.areas) {
      for (const c of area.criteria) {
        const cell = p.cells[c.id];
        if (cell.status === "unverified") {
          unverified.push(cell.note ? `${c.label} (${escapeCell(cell.note)})` : c.label);
          continue;
        }
        const refs = cell.sources.map((/** @type {string} */ r) => `[${escapeCell(p.sources[r].title)}](${sourceTarget(p.sources[r])}) ${p.sources[r].checked}`);
        out.push(`| ${escapeCell(c.label)} | ${symbolOf(cell)} | ${escapeCell(cell.note)} | ${refs.join("<br>")} |`);
      }
    }
    if (unverified.length) out.push("", `**Unverified:** ${unverified.join("; ")}.`);
  }
  return `${out.join("\n")}\n`;
}

/**
 * How much a person can use today. What is in no published release counts for
 * less than anything published, even a part of the feature, because nobody can
 * use it yet. Undefined when there is nothing to compare.
 * @param {any} cell
 */
function standing(cell) {
  const rank = { yes: 2, partial: 1, no: 0 }[/** @type {"yes" | "partial" | "no"} */ (cell.status)];
  return rank === undefined ? undefined : cell.unreleased ? rank / 4 : rank;
}

/**
 * A shorter table for another page: the rows it lists, and every row where
 * Waylode is behind a product in it, listed or not.
 * @param {{ criteria: any, products: Record<string, any> }} matrix
 * @param {any} summary
 */
export function renderSummary({ criteria, products }, summary) {
  const ids = criteria.groups.find((/** @type {any} */ g) => g.title === summary.group).products;
  const link = path.posix.relative(path.posix.dirname(summary.file), "docs/parity/MATRIX.md");
  const names = ids.map((/** @type {string} */ id) => `[${escapeCell(products[id].name)}](${link}#${id})`);
  const out = [`| Area | Capability | ${names.join(" | ")} |`, `| --- | --- |${ids.map(() => " :---: |").join("")}`];
  let shownArea = "";
  for (const [area, c] of criteria.areas.flatMap((/** @type {any} */ a) => a.criteria.map((/** @type {any} */ item) => [a.title, item]))) {
    const own = products.waylode.cells[c.id];
    const behind = ids.some((/** @type {string} */ id) => {
      const theirs = standing(products[id].cells[c.id]);
      return theirs !== undefined && theirs > (standing(own) ?? -1);
    });
    if (!behind && !summary.criteria.includes(c.id)) continue;
    const areaCell = area === shownArea ? "" : `**${escapeCell(area)}**`;
    shownArea = area;
    out.push(`| ${areaCell} | ${escapeCell(c.label)} | ${ids.map((/** @type {string} */ id) => symbolOf(products[id].cells[c.id])).join(" | ")} |`);
  }
  return out.join("\n");
}

/**
 * Every generated file with the text it should have.
 * @param {{ criteria: any, products: Record<string, any> }} matrix
 * @param {string} root
 */
function renderFiles(matrix, root) {
  /** @type {Map<string, string>} */
  const files = new Map([["docs/parity/MATRIX.md", renderMatrix(matrix)]]);
  for (const summary of matrix.criteria.summaries ?? []) {
    const begin = `<!-- BEGIN GENERATED: ${summary.marker} -->`;
    const end = `<!-- END GENERATED: ${summary.marker} -->`;
    const page = files.get(summary.file) ?? readFileSync(path.join(root, summary.file), "utf8");
    const from = page.indexOf(begin);
    const to = page.indexOf(end);
    if (from < 0 || to < from) throw new Error(`${summary.file} has no '${summary.marker}' block`);
    files.set(summary.file, `${page.slice(0, from + begin.length)}\n${renderSummary(matrix, summary)}\n${page.slice(to)}`);
  }
  return files;
}

/**
 * Web sources older than `days` on `today`.
 * @param {{ products: Record<string, any> }} matrix
 * @param {number} days
 * @param {Date} today
 */
export function staleSources({ products }, days, today) {
  const rows = [];
  for (const [product, data] of Object.entries(products)) {
    for (const [key, source] of Object.entries(data.sources)) {
      if (source.kind !== "web") continue;
      const age = Math.floor((today.getTime() - Date.parse(`${source.checked}T00:00:00Z`)) / DAY_MS);
      if (age > days) rows.push({ product, key, url: source.url, age });
    }
  }
  return rows.sort((a, b) => b.age - a.age);
}

/**
 * Whether the `<` at `at` opens a `<script>` or `<style>` element, or with
 * `from` 2 closes one. Returns the element's name, or "".
 * @param {string} html
 * @param {number} at
 * @param {number} from
 */
function scriptName(html, at, from) {
  for (const name of ["script", "style"]) {
    const end = at + from + name.length;
    if (html.slice(at + from, end).toLowerCase() === name && (end === html.length || /[\s/>]/.test(html[end]))) return name;
  }
  return "";
}

/**
 * The position of the next `>` at or after a position that never goes back, so
 * a page of `<` with no `>` is read once and not once per `<`.
 * @param {string} html
 */
function tagEnds(html) {
  let found = -2;
  return (/** @type {number} */ from) => {
    if (found === -2 || (found !== -1 && found < from)) found = html.indexOf(">", from);
    return found;
  };
}

/**
 * Every `</script>` and `</style>` of a page, in order, spaces before the `>` included.
 * @param {string} html
 */
function scriptClosers(html) {
  /** @type {Record<string, { start: number, end: number }[]>} */
  const closers = { script: [], style: [] };
  const tagEnd = tagEnds(html);
  for (let at = html.indexOf("</"); at >= 0; at = html.indexOf("</", at + 2)) {
    const name = scriptName(html, at, 2);
    if (!name) continue;
    const gt = tagEnd(at);
    if (gt >= 0) closers[name].push({ start: at, end: gt + 1 });
  }
  return closers;
}

/**
 * `html` with each `<script>` and `<style>` element replaced by a space. An
 * opening tag with no closing tag is left to `withoutTags`: many sources are
 * Markdown or code, where `<script>` is only a mention.
 * @param {string} html
 */
function withoutScripts(html) {
  const closers = scriptClosers(html);
  const passed = { script: 0, style: 0 };
  let kept = "";
  let from = 0;
  for (let at = html.indexOf("<"); at >= 0; ) {
    const name = /** @type {"" | "script" | "style"} */ (scriptName(html, at, 1));
    let next = at + 1;
    if (name) {
      while (passed[name] < closers[name].length && closers[name][passed[name]].start < at) passed[name] += 1;
      const close = closers[name][passed[name]];
      if (close) {
        kept += `${html.slice(from, at)} `;
        from = next = close.end;
      }
    }
    at = html.indexOf("<", next);
  }
  return kept + html.slice(from);
}

/**
 * `html` with each tag replaced by `gap`, read once from left to right. A tag
 * runs from `<` to the next `>`; a `<` with none is text, except that a `<script`
 * or `<style` with none takes the rest of the page. For comparing a
 * page with a quote, not for making markup safe to show.
 * @param {string} html
 * @param {string} gap
 */
function withoutTags(html, gap) {
  const tagEnd = tagEnds(html);
  let kept = "";
  let from = 0;
  for (let at = html.indexOf("<"); at >= 0; ) {
    const gt = tagEnd(at + 1);
    if (gt < 0) {
      if (scriptName(html, at, 1)) return kept + html.slice(from, at);
      at = html.indexOf("<", at + 1);
      continue;
    }
    kept += html.slice(from, at) + gap;
    from = gt + 1;
    at = html.indexOf("<", from);
  }
  return kept + html.slice(from);
}

/**
 * Folds the differences between a page's markup and its visible text, so a quote
 * matches whichever of the two was copied.
 * @param {string} text
 */
export function normalizeText(text) {
  return withoutTags(withoutScripts(text), " ")
    .replace(/&nbsp;|&#160;/g, " ")
    .replace(/&#x27;|&#39;|&apos;|&rsquo;|[‘’]/g, "'")
    .replace(/&quot;|&ldquo;|&rdquo;|[“”]/g, '"')
    .replace(/&amp;/g, "&")
    .replace(/[^\p{L}\p{N}]+/gu, " ")
    .toLowerCase()
    .trim();
}

/**
 * The two readings of a page that a quote is looked for in: `text` as it is
 * shown, and `raw` with words joined across tags and script bodies kept.
 * @param {string} html
 */
export function pageReadings(html) {
  return { raw: normalizeText(withoutTags(html, "")), text: normalizeText(html) };
}

/** @param {{ products: Record<string, any> }} matrix @param {string | undefined} only */
async function verifyQuotes({ products }, only) {
  let failed = 0;
  /** @type {Map<string, Promise<{ raw: string, text: string } | { error: string }>>} */
  const pages = new Map();
  const load = (/** @type {string} */ url) => {
    const found = pages.get(url);
    if (found) return found;
    const page = fetch(url, { headers: { "user-agent": "parity-check" }, signal: AbortSignal.timeout(30_000) })
      .then(async (r) => {
        if (!r.ok) return { error: `HTTP ${r.status}` };
        return pageReadings(await r.text());
      })
      .catch((e) => ({ error: String(e?.cause?.code ?? e?.name ?? e) }));
    pages.set(url, page);
    return page;
  };
  // Hosts are read side by side, but each host gets one request at a time.
  /** @type {Map<string, Set<string>>} */
  const byHost = new Map();
  for (const [id, product] of Object.entries(products)) {
    if (only && id !== only) continue;
    for (const cell of Object.values(product.cells)) {
      if (!cell.quote) continue;
      for (const ref of cell.sources) {
        const { kind, url } = product.sources[ref];
        if (kind !== "web") continue;
        const { host } = new URL(url);
        byHost.set(host, (byHost.get(host) ?? new Set()).add(url));
      }
    }
  }
  await Promise.all([...byHost.values()].map(async (urls) => {
    for (const url of urls) await load(url);
  }));
  for (const [id, product] of Object.entries(products)) {
    if (only && id !== only) continue;
    for (const [criterion, cell] of Object.entries(product.cells)) {
      if (!cell.quote) continue;
      const wanted = normalizeText(cell.quote);
      const outcomes = [];
      let hit = false;
      for (const ref of cell.sources) {
        const source = product.sources[ref];
        if (source.kind !== "web") continue;
        const page = await load(source.url);
        if ("error" in page) outcomes.push(`${source.url} ${page.error}`);
        else if (page.text.includes(wanted) || page.raw.includes(wanted)) hit = true;
        else outcomes.push(`${source.url} quote not on the page`);
      }
      if (!hit) {
        failed += 1;
        console.log(`${id}.${criterion}: ${outcomes.join("; ") || "no web source"}`);
      }
    }
  }
  return failed;
}

/**
 * Computes total, per-area, and per-group verified/unverified cell counts.
 * @param {{ criteria: any, products: Record<string, any> }} matrix
 */
export function computeCoverage({ criteria, products }) {
  const productIds = Object.keys(products).sort();
  let total = 0;
  let unverified = 0;
  const areas = criteria.areas.map((/** @type {any} */ area) => {
    let areaTotal = 0;
    let areaUnverified = 0;
    for (const c of area.criteria) {
      for (const pid of productIds) {
        areaTotal += 1;
        total += 1;
        if (products[pid].cells[c.id].status === "unverified") {
          areaUnverified += 1;
          unverified += 1;
        }
      }
    }
    const verified = areaTotal - areaUnverified;
    return {
      id: area.id,
      title: area.title,
      total: areaTotal,
      verified,
      unverified: areaUnverified,
      verifiedPct: areaTotal ? Number(((verified / areaTotal) * 100).toFixed(1)) : 0,
    };
  });
  const allCriteria = criteria.areas.flatMap((/** @type {any} */ a) => a.criteria);
  const groups = (criteria.groups ?? []).map((/** @type {any} */ group) => {
    let groupTotal = 0;
    let groupUnverified = 0;
    for (const pid of group.products) {
      for (const c of allCriteria) {
        groupTotal += 1;
        if (products[pid].cells[c.id].status === "unverified") groupUnverified += 1;
      }
    }
    const verified = groupTotal - groupUnverified;
    return {
      title: group.title,
      total: groupTotal,
      verified,
      unverified: groupUnverified,
      verifiedPct: groupTotal ? Number(((verified / groupTotal) * 100).toFixed(1)) : 0,
    };
  });
  const verified = total - unverified;
  return {
    total,
    verified,
    unverified,
    verifiedPct: total ? Number(((verified / total) * 100).toFixed(1)) : 0,
    areas,
    groups,
  };
}

/**
 * Formats coverage counts as a human-readable summary.
 * @param {ReturnType<typeof computeCoverage>} coverage
 */
export function formatCoverage(coverage) {
  const lines = [
    `Total: ${coverage.verified}/${coverage.total} verified (${coverage.verifiedPct.toFixed(1)}%), ${coverage.unverified} unverified`,
    "",
    "By area:",
  ];
  for (const area of coverage.areas) {
    lines.push(
      `  ${area.id.padEnd(10)} ${String(area.unverified).padStart(3)} unverified / ${String(area.total).padStart(3)} total (${area.verifiedPct.toFixed(1)}% verified)  ${area.title}`,
    );
  }
  if (coverage.groups.length) {
    lines.push("", "By product group:");
    for (const group of coverage.groups) {
      lines.push(
        `  ${group.title.padEnd(18)} ${String(group.unverified).padStart(3)} unverified / ${String(group.total).padStart(3)} total (${group.verifiedPct.toFixed(1)}% verified)`,
      );
    }
  }
  return lines.join("\n");
}

/** @param {string[]} argv */
export async function main(argv, root = REPO_ROOT) {
  const matrix = loadMatrix(root);
  const problems = validateMatrix(matrix, (p) => existsSync(path.join(root, p)));
  if (problems.length) {
    console.error(`parity-matrix: ${problems.length} problem(s)\n${problems.map((p) => `  ${p}`).join("\n")}`);
    return 1;
  }
  const [mode, value] = argv;
  if (mode === "--coverage") {
    console.log(formatCoverage(computeCoverage(matrix)));
    return 0;
  }
  if (mode === "--stale") {
    const days = value === undefined ? DEFAULT_STALE_DAYS : Number(value);
    if (!Number.isInteger(days) || days < 0) {
      console.error("parity-matrix: --stale takes a whole number of days");
      return 2;
    }
    const rows = staleSources(matrix, days, new Date());
    for (const row of rows) console.log(`${row.age}d  ${row.product}  ${row.url}`);
    console.log(`${rows.length} source(s) older than ${days} days`);
    return 0;
  }
  if (mode === "--verify-quotes") {
    if (value !== undefined && !Object.hasOwn(matrix.products, value)) {
      console.error(`parity-matrix: no product '${value}'`);
      return 2;
    }
    const failed = await verifyQuotes(matrix, value);
    console.log(`${failed} quote(s) could not be confirmed`);
    return failed ? 1 : 0;
  }
  if (mode !== undefined && mode !== "--check") {
    console.error(`parity-matrix: unknown argument '${mode}'`);
    return 2;
  }
  let current = true;
  for (const [file, text] of renderFiles(matrix, root)) {
    const target = path.join(root, file);
    if (existsSync(target) && readFileSync(target, "utf8") === text) continue;
    if (mode === "--check") {
      console.error(`parity-matrix: ${file} is out of date; run \`node scripts/parity-matrix.mjs\``);
      current = false;
    } else writeFileSync(target, text);
  }
  return current ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
