import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { LAZY_MENU_COMMAND_NAMES } from "../desktop/menuCommandsLazy";

/**
 * The entry chunk has a hard byte budget (`MAX_PRODUCTION_CHUNK_BYTES` in
 * vite.config.ts), and `vite build` is the only thing that measures it — neither
 * `bun run check` nor this suite builds. These three components are the ones
 * moved out of the entry chunk to get back under it (663 KB against 640 KB), so
 * this pins the move. It is deliberately stricter than the budget: it rejects any
 * static import, including one from inside an already-lazy chunk (harmless to the
 * entry chunk today, but one refactor from not being), so a new static importer
 * has to be a conscious change to this list.
 */
const src = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

function sourceFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) return sourceFiles(full);
    if (!/\.(svelte|ts)$/.test(entry.name) || entry.name.endsWith(".test.ts")) return [];
    return [full];
  });
}

// The tour, the merge dialog and the guide art left the entry chunk to get it
// under budget. The dialogs after them were already deferred by App.svelte's
// own loaders and are pinned here so that stays true: none is on screen at
// first paint, and Settings alone is 134 kB of the app.
//
// The host-load strip and the repository logo browser joined the list when
// they first landed (e8f7bad9c): with both imported statically the entry chunk
// was 656 KB against the 640 KB budget, and `bun run build` failed. The strip is
// on screen at startup, so LazyMount fetches it as the status bar mounts; the
// browser opens from a tab's menu and is warmed after first paint.
//
// The customizability port added three more. Mod slots and the mods store only
// matter once a mod is installed, and the language mix is a status-bar readout,
// so none is needed to paint: the slot hosts load as the bars mount, the mods
// store after the first paint (lib/mods/boot, below).
const DEFERRED = [
  "HostLoadSegment",
  "LanguageSegment",
  "mods/SlotHost",
  "RepoLogoBrowser",
  "onboarding/WorkspacePresetPicker",
  "onboarding/ProductTour",
  "MergeBranchDialog",
  "ViewGuideArt",
  "SettingsModal",
  "CommandPalette",
  "ShortcutsModal",
  "DiagnosticsModal",
  "onboarding/SetupWizard",
  "NativeNotificationBridgeView",
  "InterruptedAgentsNotice",
];
const files = sourceFiles(src).map((path) => ({ path, text: readFileSync(path, "utf8") }));

describe("entry-chunk budget: components kept out of the startup bundle", () => {
  for (const component of DEFERRED) {
    const leaf = component.split("/").pop();
    it(`${leaf} is only ever reached through a dynamic import`, () => {
      const staticImport = new RegExp(
        `^\\s*import\\s+(?!type\\b)[^;]*?from\\s+["'][^"']*/${leaf}\\.svelte["']|^\\s*import\\s+["'][^"']*/${leaf}\\.svelte["']`,
        "m",
      );
      const offenders = files.filter((file) => staticImport.test(file.text)).map((file) => file.path);
      expect(offenders).toEqual([]);
      const dynamic = new RegExp(`import\\(\\s*["'][^"']*/${leaf}\\.svelte["']\\s*\\)`);
      expect(files.some((file) => dynamic.test(file.text))).toBe(true);
    });
  }
});

describe("entry-chunk budget: quit and menu code load when asked for", () => {
  const app = readFileSync(join(src, "App.svelte"), "utf8");
  it("App.svelte reaches the quit questions and menu commands only through dynamic imports", () => {
    for (const module of ["terminal/quitChoice", "terminal/quitGuard", "mavi/quit", "desktop/menuCommands"]) {
      const staticImport = new RegExp(`^\\s*import\\s+(?!type\\b)[^;]*from\\s+["'][^"']*/${module}["']`, "m");
      expect(app, `${module} is statically imported`).not.toMatch(staticImport);
    }
    expect(app).toContain('import("./lib/terminal/quitChoice")');
    // The first pick waits for a chunk, so it must be re-checked when it lands.
    // The guard's behaviour (workspace read AT THE PICK, quit, workspace and the
    // dispatcher's open-prompt rule) is tested on createMenuPickGuard itself; here
    // the wiring is pinned: exactly one lazy set, built with that factory, fed
    // App's own quit flag and prompt probe, and no other way to reach the set.
    expect(app.match(/createLazyMenuCommands\(/g)).toHaveLength(1);
    expect(app).toMatch(
      /^\s*\.\.\.createLazyMenuCommands\(\s*undefined,\s*createMenuPickGuard\(\{\s*readRepo: \(\) => get\(repoStore\),\s*quitRequested: \(\) => exitRequestPending,\s*promptOpen: isPromptOpen,\s*\}\),\s*\),$/m,
    );
    expect(app.match(/createMenuPickGuard\(/g)).toHaveLength(1);
  });

  it("no handler written beside the lazy set can override one of its commands", () => {
    // `...createLazyMenuCommands(...)` is spread first, so a later key of the same
    // name (`checkUpdates: () => ...`, a method, a shorthand) replaces the guarded
    // handler and the pick runs unguarded. Every top-level key of the handlers
    // object is checked against the lazy set's names.
    const app = readFileSync(join(src, "App.svelte"), "utf8");
    const start = app.indexOf("const shellHandlers: NativeShellHandlers = {");
    expect(start).toBeGreaterThan(-1);
    const end = app.indexOf("\n    };", start);
    expect(end).toBeGreaterThan(start);
    const body = app.slice(start, end).split("\n").slice(1);
    const topLevel = body.filter((line) => /^ {6}[A-Za-z_$."']/.test(line));
    const keys = topLevel
      .map((line) => line.match(/^ {6}(?:async\s+)?(?:\.\.\.)?["']?([A-Za-z_$][\w$]*)["']?\s*(?:[:(,?]|$)/)?.[1])
      .filter((key): key is string => key !== undefined);
    // The extraction must see the object (the spread's own line, plus real keys).
    expect(keys).toContain("canDispatch");
    expect(keys).toContain("createLazyMenuCommands");
    const unnamed = topLevel.filter((line) => !/^ {6}(?:async\s+)?(?:\.\.\.)?["']?[A-Za-z_$][\w$]*["']?\s*(?:[:(,?]|$)/.test(line));
    expect(unnamed, "an unrecognised key shape beside the lazy set").toEqual([]);
    const overrides = keys.filter((key) => LAZY_MENU_COMMAND_NAMES.includes(key));
    expect(overrides).toEqual([]);
  });

  it("no other eager module statically imports them either", () => {
    // Only modules behind a deferred component may: CommandPalette (palette/catalog)
    // and SettingsModal (KeepTerminalsSetting). A new static importer elsewhere
    // would put the code back in the entry chunk without App.svelte changing.
    const allowed = new Set(["lib/palette/catalog.ts", "lib/components/KeepTerminalsSetting.svelte"]);
    const staticImport =
      /^\s*import\s+(?!type\b)[^;]*?from\s+["'][^"']*(?:\/quitChoice|\/quitGuard|mavi\/quit|\/menuCommands)["']/m;
    const importers = files
      .map((file) => file.path.slice(src.length + 1))
      .filter((path, index) => staticImport.test(files[index].text) && !allowed.has(path));
    expect(importers).toEqual([]);
  });

  it("a quit whose chunk will not load is cancelled and reported, never left pending", () => {
    const start = app.indexOf("async function answerNativeExitRequest()");
    const body = app.slice(start, app.indexOf("\n  }\n", start));
    expect(body).toMatch(
      /await loadQuitCode\(\);\s*\} catch \(error\) \{\s*diagnostics\.error\("desktop:quit-guard", error\);\s*toastStore\.error\([^\n]*\);\s*cancelNativeExitRequest\(\);\s*return;/,
    );
  });
});

describe("entry-chunk budget: the mods store stays off the startup path", () => {
  const app = readFileSync(join(src, "App.svelte"), "utf8");
  it("App.svelte never imports the mods store or its action table statically", () => {
    expect(app).not.toMatch(/^\s*import\s+(?!type\b)[^;]*from\s+["'][^"']*\/mods\/modStore["']/m);
    expect(app).not.toMatch(/^\s*import\s+(?!type\b)[^;]*from\s+["'][^"']*\/palette\/actionRegistry["']/m);
    expect(app).toContain('import("./lib/mods/boot")');
  });
  it("lib/mods/boot is only reached through a dynamic import", () => {
    const staticImport = /^\s*import\s+(?!type\b)[^;]*?from\s+["'][^"']*\/mods\/boot["']/m;
    expect(files.filter((file) => staticImport.test(file.text)).map((file) => file.path)).toEqual([]);
  });
});
