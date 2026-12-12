import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * The stress harness is the only place a Svelte `$effect` actually runs — the
 * unit suite compiles it out — so it is where reactive loops, ResizeObserver
 * gaps and layout faults are caught. That makes its mock IPC layer load-bearing
 * in a way a fixture normally is not: **a harness returning a shape the app no
 * longer reads makes a verification that could not run look like one that ran
 * and passed.**
 *
 * That is not hypothetical. `cmd_get_language_stats` sat in this file returning
 * `{languages, total_code_lines}` long after the real command started returning
 * `{stats, truncated, scanned_files, candidate_files}`; every harness run since
 * had been exercising an empty language bar and reporting it as fine.
 *
 * So the fixtures are checked against the interfaces they stand in for, and the
 * field list is *derived* from `types.ts` rather than restated here — a
 * hand-copied list is the same staleness one level up.
 */

const src = (rel: string) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), "utf8");

const harness = src("../harness/stress.html");
const fleetTypes = src("../src/lib/fleet/types.ts");
const healthTypes = src("../src/lib/health/types.ts");
const codeintelTypes = src("../src/lib/codeintel/types.ts");
const coverageTypes = src("../src/lib/coverage/types.ts");
const terminalTypes = src("../src/lib/terminal/runResult.ts");

/**
 * The harness with its comments removed.
 *
 * The comments in that file deliberately name the *wrong* shapes they exist to
 * warn about, so a raw substring search would find `total_code_lines` in the
 * paragraph explaining why it must never come back.
 */
const fixtures = harness.replace(/\/\/[^\n]*/g, "");

/** Field names of a TS interface, ignoring comments and nested members. */
function fieldsOf(source: string, name: string): string[] {
  const found = new RegExp(`export interface ${name}(?:<[^>]+>)? \\{`).exec(source);
  if (!found) throw new Error(`interface ${name} not found`);
  const start = found.index;
  const body = source.slice(start, source.indexOf("\n}", start));
  const fields: string[] = [];
  for (const line of body.split("\n").slice(1)) {
    const match = /^ {2}(\w+)\??:/.exec(line);
    if (match) fields.push(match[1]);
  }
  return fields;
}

describe("the stress harness stands in for the real IPC layer", () => {
  it("finds the interfaces it is checking against", () => {
    // A rename that silently emptied these lists would turn this whole file
    // into a test that passes by measuring nothing.
    expect(fieldsOf(fleetTypes, "FleetMetrics").length).toBeGreaterThan(20);
    expect(fieldsOf(fleetTypes, "FleetCommitStats").length).toBeGreaterThan(8);
    expect(fieldsOf(fleetTypes, "FleetRepoFacet").length).toBeGreaterThan(8);
    expect(fieldsOf(healthTypes, "NpmManifest").length).toBeGreaterThan(8);
    expect(fieldsOf(codeintelTypes, "CodeintelDeadSymbol").length).toBeGreaterThan(3);
    expect(fieldsOf(codeintelTypes, "CodeintelStatus").length).toBeGreaterThan(6);
    expect(fieldsOf(codeintelTypes, "CodeintelResponse").length).toBeGreaterThan(5);
  });

  for (const name of ["FleetMetrics", "FleetCommitStats", "FleetRepoFacet", "FleetSnapshot"]) {
    it(`supplies every ${name} field the grid may read`, () => {
      const missing = fieldsOf(fleetTypes, name).filter(
        // `field: value` or the ES6 shorthand `field,` / `field }`.
        (field) => !new RegExp(`\\b${field}\\s*[:,}]`).test(fixtures),
      );
      expect(missing, `harness fixture is missing ${name}: ${missing.join(", ")}`).toEqual([]);
    });
  }

  it("returns the language report in the shape the app actually parses", () => {
    // The exact regression above. `stats` is the field the app reads; the old
    // `total_code_lines` shape must not come back.
    expect(fixtures).toContain("cmd_get_language_stats");
    expect(fixtures).toMatch(/stats:/);
    expect(fixtures).not.toContain("total_code_lines");
  });

  it("gives every repository in a sweep the same anchor", () => {
    // Per-repository commit series are summed bucket for bucket, which is only
    // meaningful when they share an anchor. A fixture that varied it per row
    // would exercise only the mismatch path and never the sum.
    expect(fixtures).toContain("anchor_epoch: anchor");
  });

  it("includes a repository with no baseline, so the no-delta path is exercised", () => {
    // A first scan has no direction. If every fixture row had a baseline, the
    // "render no chip at all" branch would never run in the harness.
    expect(fixtures).toMatch(/loc_prev:\s*i === 0 \? null/);
  });

  it("answers every command HealthPanel invokes on mount", () => {
    // invoke returns null for a missing key. HealthPanel then reads
    // `.available` and `.length` off that null and throws; the throw tears
    // the pane's effects down, so a loop would look like a clean run.
    for (const cmd of [
      "cmd_scan_deps_health",
      "cmd_github_dependabot_alerts",
      "cmd_github_code_scanning_alerts",
      "cmd_codeintel_dead_symbols",
      "cmd_codeintel_status",
    ]) {
      expect(fixtures, `HealthPanel invoke ${cmd} is missing from FIXTURES`).toContain(cmd);
    }
  });

  for (const [source, name] of [
    [healthTypes, "NpmManifest"],
    [healthTypes, "DepsHealthReport"],
    [healthTypes, "DependabotReport"],
    [healthTypes, "DependabotAlertInfo"],
    [healthTypes, "CodeScanningReport"],
    [healthTypes, "CodeScanningAlertInfo"],
    [healthTypes, "Vulnerability"],
    [healthTypes, "OutdatedPackage"],
    [healthTypes, "HealthIssue"],
    [healthTypes, "AuditSummary"],
    [healthTypes, "EcosystemHint"],
    [healthTypes, "ScanLimitNotice"],
    [codeintelTypes, "CodeintelDeadSymbol"],
    [codeintelTypes, "CodeintelStatus"],
    [codeintelTypes, "CodeintelResponse"],
    [codeintelTypes, "CodeintelRungHistogram"],
    [coverageTypes, "CoverageFamilyStatus"],
    [coverageTypes, "CoverageReport"],
    [coverageTypes, "FileCoverage"],
    [terminalTypes, "TerminalRunResult"],
    [terminalTypes, "TerminalSpawned"],
  ] as const) {
    it(`supplies every ${name} field Health/Coverage/Terminal may read`, () => {
      const missing = fieldsOf(source, name).filter(
        (field) => !new RegExp(`\\b${field}\\s*[:,}]`).test(fixtures),
      );
      expect(missing, `harness fixture is missing ${name}: ${missing.join(", ")}`).toEqual([]);
    });
  }
});

/**
 * The check above proves a field *name* appears; it cannot see that the value
 * has the wrong type. `source_freshness` is where that distinction bites,
 * because the same name is a boolean on `CodeintelStatus` and a mandatory
 * object on `CodeintelResponse` — and `parseSourceFreshness` throws on the
 * wrong one, turning the whole answer into a failed read.
 *
 * That is not hypothetical either. `harness/paletteChecks.js` omitted the
 * object entirely, so every symbol search resolved as "Search failed" and the
 * palette harness had been timing out through a release; `harness/stress.html`
 * carried the retired boolean, and `harness/uncommitted.html` made DiffViewer
 * report "impact request failed" in place of the reason its fixture supplied.
 *
 * Both axes are derived: the commands from the client that parses them, the
 * files from the harness directory.
 */
const parsedResponseCommands = [
  ...src("../src/lib/codeintel/client.ts").matchAll(/asResponse\("(cmd_\w+)"\)/g),
].map((match) => match[1]);

const harnessDir = fileURLToPath(new URL("../harness", import.meta.url));
const harnessFixtureFiles = readdirSync(harnessDir).filter((name) =>
  /\.(html|js|ts|svelte)$/.test(name),
);

describe("harness fixtures speak the CodeintelResponse wire shape", () => {
  it("derives both the command list and the files to scan", () => {
    // A rename on either side would otherwise empty this check silently.
    // af5b42313 stripped the Labs graph commands from the client, leaving three
    // `asResponse` readers (search, impact_at_rung, dead_symbols); the floor is
    // the number that exist, so losing one more is still noticed.
    expect(parsedResponseCommands.length).toBeGreaterThanOrEqual(3);
    expect(harnessFixtureFiles.length).toBeGreaterThan(5);
  });

  for (const file of harnessFixtureFiles) {
    // Comments in these files deliberately name the wrong shapes they warn
    // about, exactly as in stress.html above.
    const body = readFileSync(`${harnessDir}/${file}`, "utf8").replace(/\/\/[^\n]*/g, "");
    const mocked = parsedResponseCommands.filter((cmd) => new RegExp(`\\b${cmd}\\b`).test(body));
    if (!mocked.length) continue;
    it(`${file} carries a freshness object for ${mocked.join(", ")}`, () => {
      // `fresh: null` plus a reason is a legitimate answer; a missing object and
      // a bare boolean are both rejected by parseSourceFreshness.
      expect(body, `${file} mocks ${mocked.join(", ")} without a source_freshness object`).toMatch(
        /source_freshness\s*:\s*\{/,
      );
    });
  }
});

/**
 * Two ways the stress harness came to report clean while exercising nothing.
 *
 * It hand-rolled `window.__TAURI_INTERNALS__`, answering `plugin:event|listen`
 * with null and installing no `__TAURI_EVENT_PLUGIN_INTERNALS__`: no `listen()`
 * ever registered, and every unlisten on teardown threw reading
 * `unregisterListener` (ManviOpsPanel's chaos remount). `harness/tauriMocks.ts`
 * is the mock layer every other harness uses, so stress.html uses it too.
 *
 * And `termtabs` found the terminal opener by markup shape and copy — buttons
 * in the tablist's parent WITHOUT an aria-label — until the opener became an
 * icon button labelled "New Shell session" outside that parent. Every run then
 * opened zero tabs. It now selects by the panel's own `data-terminal-*`
 * attributes, so each one it names must exist on the panel.
 */
describe("the stress harness can arm what it claims to stress", () => {
  const terminalPanel = src("../src/lib/components/TerminalPanel.svelte");

  it("installs IPC through the shared mock layer, not a hand-rolled one", () => {
    expect(fixtures).toMatch(/mockIPC\([\s\S]*shouldMockEvents: true/);
    expect(fixtures).not.toMatch(/window\.__TAURI_INTERNALS__\s*=/);
  });

  it("finds terminal tabs by attributes TerminalPanel actually renders", () => {
    const selectors = [
      ...new Set([...fixtures.matchAll(/\[(data-terminal-[\w-]+)/g)].map((match) => match[1])),
    ];
    // The opener is the one the scenario cannot arm without; a list that lost
    // it would turn this into a check of nothing.
    expect(selectors).toContain("data-terminal-new");
    const missing = selectors.filter(
      (name) => !new RegExp(`\\b${name}(?=[\\s=>])`).test(terminalPanel),
    );
    expect(
      missing,
      `stress.html selects ${missing.join(", ")}, which TerminalPanel.svelte never renders`,
    ).toEqual([]);
  });
});

/**
 * WebKit's JIT keeps reading the real value of a DOM accessor in code it has
 * already optimised, even after a harness redefines the property mid-run. That
 * is how terminal.html's zoom check came to fail on every WKWebView run once
 * svelte 5.59 changed what was hot. So a page fakes a host value only through
 * `harness/hostOverrides.js`, a classic script that installs one accessor per
 * property before any module runs. It never redefines the property itself.
 */
describe("harness pages fake host values only through hostOverrides.js", () => {
  const dir = fileURLToPath(new URL("../harness/", import.meta.url));
  const files = readdirSync(dir).filter(
    (name) => /\.(html|js|ts)$/.test(name) && name !== "hostOverrides.js",
  );
  const code = (name: string) =>
    readFileSync(dir + name, "utf8")
      .replace(/\/\*[\s\S]*?\*\//g, "")
      .replace(/(^|[^:"'`])\/\/[^\n]*/g, "$1");
  const users = files.filter((name) => code(name).includes("__gpStubs"));

  it("finds the pages that fake a host value", () => {
    // A rename that emptied this list would leave the checks below checking nothing.
    expect(users).toEqual(
      expect.arrayContaining([
        "terminal.html",
        "tasksChecks.js",
        "settings.html",
        "svg-preview.html",
      ]),
    );
  });

  it("redefines no navigator, window or document property mid-run", () => {
    const offenders = files.filter((name) =>
      /Object\.defineProperty\(\s*(?:window\.)?(?:navigator|window|document)\s*,/.test(code(name)),
    );
    expect(offenders).toEqual([]);
  });

  it("loads hostOverrides.js as a classic script before the first module on every page that uses it", () => {
    const html = files.filter((name) => name.endsWith(".html"));
    // A page uses the stubs itself or through a checks module it loads.
    const usesStubs = (page: string) =>
      users.some((user) => user === page || code(page).includes(`./${user}`));
    const pages = html.filter(usesStubs);
    expect(pages.length).toBeGreaterThan(10);
    const late = pages.filter((page) => {
      const text = code(page);
      const tag = text.search(/<script src="\.\/hostOverrides\.js"><\/script>/);
      const firstScript = text.search(/<script\b/);
      return tag === -1 || tag !== firstScript;
    });
    expect(late, `${late.join(", ")} use __gpStubs without loading hostOverrides.js first`).toEqual(
      [],
    );
  });

  it("wraps each property it is asked to fake, and refuses a key it does not know", () => {
    const shared = readFileSync(dir + "hostOverrides.js", "utf8");
    for (const [target, name] of [
      ["window", "innerWidth"],
      ["window", "innerHeight"],
      ["document", "hidden"],
      ["navigator", "clipboard"],
      ["window", "ClipboardItem"],
    ]) {
      expect(shared).toContain(`wrap(${target}, "${name}", "${name}")`);
    }
    const keys = new Set(
      [
        ...files
          .map(code)
          .join("\n")
          .matchAll(/__gpStubs\.(?:set|clear)\("(\w+)"/g),
      ].map((m) => m[1]),
    );
    const unknown = [...keys].filter((key) => !shared.includes(`"${key}")`));
    expect(unknown).toEqual([]);
  });
});
