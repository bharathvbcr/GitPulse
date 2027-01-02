// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
//
// The workspace actions (fetch/pull all, the work-in-progress roll-up) were moved
// out when Vite 8.4.0 (Dependabot #69) took the entry chunk from 638946 to 641004
// bytes against the 640000 budget: they draw only with a second repository open.
const DEFERRED = [
  "HostLoadSegment",
  "WorkspaceActions",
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
  "RepoPanel",
  "BranchList",
  "WorktreesPanel",
  "RepoTabBarMenus",
  "RepoGroupPicker",
  "HarnessBadge",
  "AgentCommitMenu",
  "CommitComposer",
  "mavi/MaviBridge",
];
const files = sourceFiles(src).map((path) => ({ path, text: readFileSync(path, "utf8") }));

/**
 * The top-level entries of the object literal opening at `open`, split at depth-0
 * commas, with comments dropped and string and template contents kept whole.
 */
function topLevelEntries(text: string, open: number): string[] {
  expect(text[open]).toBe("{");
  const entries: string[] = [];
  let current = "";
  let depth = 0;
  for (let i = open + 1; i < text.length; i++) {
    const ch = text[i];
    if (ch === "/" && text[i + 1] === "/") {
      i = text.indexOf("\n", i) - 1;
    } else if (ch === "/" && text[i + 1] === "*") {
      i = text.indexOf("*/", i) + 1;
    } else if (ch === '"' || ch === "'" || ch === "`") {
      let j = i + 1;
      while (text[j] !== ch) j += text[j] === "\\" ? 2 : 1;
      current += text.slice(i, j + 1);
      i = j;
    } else if (ch === "(" || ch === "[" || ch === "{") {
      depth++;
      current += ch;
    } else if (ch === ")" || ch === "]" || (ch === "}" && depth > 0)) {
      depth--;
      current += ch;
    } else if (ch === "}") {
      break;
    } else if (ch === "," && depth === 0) {
      entries.push(current.trim());
      current = "";
    } else {
      current += ch;
    }
  }
  if (current.trim()) entries.push(current.trim());
  return entries.filter((entry) => entry !== "");
}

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
    // `...createLazyMenuCommands(...)` is spread first, so a later entry that names
    // one of its commands (`checkUpdates: () => ...`, a method, a shorthand, a
    // computed or quoted key, a second spread, an assignment after the literal)
    // replaces the guarded handler and the pick runs unguarded. The handlers
    // object is split into its top-level entries (strings and comments aside), and
    // every entry has to be a plain key that is not a lazy command, or the one
    // spread of the lazy set.
    const start = app.indexOf("const shellHandlers: NativeShellHandlers = {");
    expect(start).toBeGreaterThan(-1);
    const entries = topLevelEntries(app, app.indexOf("{", app.indexOf("=", start)));
    const spreads = entries.filter((entry) => entry.startsWith("..."));
    expect(spreads.map((entry) => entry.slice(0, 26))).toEqual(["...createLazyMenuCommands("]);
    const keyOf = (entry: string) => entry.match(/^(?:async\s+)?(?:(?:get|set)\s+)?(?:([A-Za-z_$][\w$]*)|"([^"]*)"|'([^']*)')\s*(?:[:(,?]|$)/);
    const plain = entries.filter((entry) => !entry.startsWith("..."));
    const unnamed = plain.filter((entry) => !keyOf(entry));
    expect(unnamed.map((entry) => entry.slice(0, 40)), "a key shape the scan cannot name").toEqual([]);
    const keys = plain.map((entry) => {
      const match = keyOf(entry)!;
      return match[1] ?? match[2] ?? match[3];
    });
    // The extraction must see the object, not an empty or truncated slice of it.
    expect(keys).toContain("canDispatch");
    expect(keys).toContain("setDropActive");
    expect(keys.filter((key) => LAZY_MENU_COMMAND_NAMES.includes(key))).toEqual([]);
    expect(new Set(keys).size).toBe(keys.length);
    // Nothing reaches into the object after the literal: every other mention of
    // `shellHandlers` is the declaration or the plain hand-off as an argument.
    const mentions = [...app.matchAll(/\bshellHandlers\b(\s*[^\s])?/g)].map((match) => match[1]?.trim());
    expect(mentions, "the declaration and one hand-off, nothing assigned or spread into it").toEqual([":", ","]);
    // The hand-off to boot is the bare identifier, alone on its line as the last
    // argument. A spread followed by overrides (`{ ...shellHandlers, checkUpdates }`),
    // `Object.assign({}, shellHandlers, {...})` or any other wrapper puts something
    // after the guarded set that this scan of the literal cannot see.
    expect(app).toMatch(/\[\.\.\.\$repoStore\.recentRepos\],\n[ \t]*shellHandlers,\n[ \t]*\);/);
    // And no other object literal in App.svelte names a lazy command as a key.
    const keyed = LAZY_MENU_COMMAND_NAMES.filter((name) => new RegExp(`(?<![\\w$.])${name}\\s*:(?!:)`).test(app.replace(/\/\/[^\n]*/g, "")));
    expect(keyed, "a lazy command defined as a key somewhere in App.svelte").toEqual([]);
  });

  it("no other eager module statically imports them either", () => {
    // Only modules behind a deferred component may: CommandPalette (palette/catalog)
    // and SettingsModal (KeepTerminalsSetting). A new static importer elsewhere
    // would put the code back in the entry chunk without App.svelte changing.
    const allowed = new Set(["lib/palette/catalog.ts", "lib/components/KeepTerminalsSetting.svelte"]);
    const staticImport =
      /^\s*import\s+(?!type\b)[^;]*?from\s+["'][^"']*(?:\/quitChoice|\/quitGuard|mavi\/quit|\/menuCommands)["']/m;
    const importers = files
      // Forward slashes on every OS, as the allowed set is written.
      .map((file) => file.path.slice(src.length + 1).replace(/\\/g, "/"))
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

describe("entry-chunk budget: leaked modules stay out of the startup graph", () => {
  it("CommitComposer defers MarkdownBody so markdownLinks and terminal/links stay lazy", () => {
    const composer = readFileSync(join(src, "lib/components/CommitComposer.svelte"), "utf8");
    expect(composer).not.toMatch(/^\s*import\s+(?!type\b)[^;]*from\s+["'][^"']*\/MarkdownBody\.svelte["']/m);
    expect(composer).toContain("loadMarkdownBody");
    const loaders = readFileSync(join(src, "lib/components/lazyLoaders.ts"), "utf8");
    expect(loaders).toMatch(/import\(\s*["']\.\/MarkdownBody\.svelte["']\s*\)/);
  });

  it("WorktreesPanel and App reach workbench/taskOpen only through dynamic imports", () => {
    const staticTaskOpen = /^\s*import\s+(?!type\b)[^;]*from\s+["'][^"']*\/workbench\/taskOpen["']/m;
    const worktrees = readFileSync(join(src, "lib/components/WorktreesPanel.svelte"), "utf8");
    expect(worktrees).not.toMatch(staticTaskOpen);
    expect(worktrees).toContain('import("../workbench/taskOpen")');

    const app = readFileSync(join(src, "App.svelte"), "utf8");
    expect(app).not.toMatch(staticTaskOpen);
    expect(app).toContain('import("./lib/workbench/taskOpen")');
  });

  it("terminal/gpuRenderer is only statically imported by the lazy terminal session", () => {
    const allowed = new Set(["lib/components/TerminalSession.svelte"]);
    const staticGpu = /^\s*import\s+(?!type\b)[^;]*?from\s+["'][^"']*\/gpuRenderer["']/m;
    const importers = files
      .map((file) => file.path.slice(src.length + 1).replace(/\\/g, "/"))
      .filter((path, index) => staticGpu.test(files[index].text) && !allowed.has(path));
    expect(importers).toEqual([]);
  });
});

describe("entry-chunk budget: deferred boot and CSS partitioning", () => {
  const app = readFileSync(join(src, "App.svelte"), "utf8");
  const appCss = readFileSync(join(src, "app.css"), "utf8");

  it("App.svelte defers post-first-paint boot wiring into lib/boot/postMountBoot", () => {
    for (const mod of [
      "runtime/idleShedderWiring",
      "stores/resourceBudgetWiring",
      "updates/updateCheck",
      "health/githubAlerts",
    ]) {
      const staticImport = new RegExp(`^\\s*import\\s+(?!type\\b)[^;]*from\\s+["'][^"']*${mod}["']`, "m");
      expect(app, `${mod} is statically imported by App.svelte`).not.toMatch(staticImport);
    }
    expect(app).toContain('import("./lib/boot/postMountBoot")');
    const staticBoot = /^\s*import\s+(?!type\b)[^;]*?from\s+["'][^"']*\/boot\/postMountBoot["']/m;
    expect(files.filter((file) => staticBoot.test(file.text)).map((file) => file.path)).toEqual([]);
  });

  it("partitions Markdown, terminal block-chip and moving-wallpaper CSS out of eager src/app.css", () => {
    expect(appCss).not.toContain(".gp-markdown {");
    expect(appCss).not.toContain(".gp-block-deco");
    expect(appCss).not.toContain("@keyframes gp-wp-");
  });

  it('keeps @source "../harness" out of eager src/app.css', () => {
    expect(appCss).not.toContain('@source "../harness"');
  });

  it("keeps utilities that only a test file names out of the shipped sheet", () => {
    expect(appCss).toContain('@source not "./**/*.test.ts";');
  });

  it("loads the spend pill and the page's drop targets after first paint, and no task deletion for a tab title", () => {
    const app = readFileSync(join(src, "App.svelte"), "utf8");
    const bar = readFileSync(join(src, "lib/components/StatusBar.svelte"), "utf8");
    expect(app).not.toMatch(/import FileDropTargets from/);
    expect(app).toContain("load={loadFileDropTargets}");
    expect(bar).not.toMatch(/import LiveSpendHud from/);
    expect(bar).toContain("load={loadLiveSpendHud}");
    expect(readFileSync(join(src, "lib/workbench/taskTabs.ts"), "utf8")).not.toContain('"./taskDelete"');
  });

  it("blocks static mavi/store.svelte imports from eager shell modules", () => {
    // Only modules behind lazy view/mount boundaries (MaviView, MaviBridge,
    // AgentsView, CodeView/LivePulseDashboard, WorkView/Dashboard, CommandPalette) or mavi/navigate
    // (itself dynamically imported from eager callers) may statically import
    // mavi/store.svelte. Eager shell chrome reads via mavi/summaryFacade.svelte.
    const allowed = new Set([
      "lib/mavi/navigate.ts",
      "lib/palette/catalog.ts",
      "lib/components/AgentsView.svelte",
      "lib/components/dashboard/AgentsCard.svelte",
      "lib/components/files/LivePulseDashboard.svelte",
    ]);
    // AgentsCard earns its place only while the one way to the cards is a dynamic import.
    const dashboardImporters = files.filter((file) => /from\s+["'][^"']*\/Dashboard\.svelte["']/.test(file.text));
    expect(dashboardImporters.map((file) => file.path)).toEqual([]);
    expect(readFileSync(join(src, "lib/components/WorkView.svelte"), "utf8")).toContain('() => import("./dashboard/Dashboard.svelte")');
    const staticMaviStore = /^\s*import\s+(?!type\b)[^;]*?from\s+["'][^"']*\/mavi\/store\.svelte["']/m;
    const offenders = files
      .map((file) => file.path.slice(src.length + 1).replace(/\\/g, "/"))
      .filter((path, index) => {
        if (!staticMaviStore.test(files[index].text)) return false;
        if (allowed.has(path) || path.startsWith("lib/components/mavi/")) return false;
        return true;
      });
    expect(offenders).toEqual([]);
  });

  it("keeps VSIX, presets, procedural backdrops, wallpaper store, and motion off the eager startup path", () => {
    const interfaceStore = readFileSync(join(src, "lib/stores/interfaceStore.ts"), "utf8");
    const apply = readFileSync(join(src, "lib/ui/appearance/apply.ts"), "utf8");
    for (const mod of [
      "appearance/vscodeTheme",
      "appearance/themeFile",
      "appearance/presets",
      "appearance/backdrops",
      "appearance/wallpaperStore",
      "appearance/wallpaperMotion",
    ]) {
      const staticImport = new RegExp(`^\\s*import\\s+(?!type\\b)[^;]*?from\\s+["'][^"']*${mod}["']`, "m");
      expect(interfaceStore, `interfaceStore.ts statically imports ${mod}`).not.toMatch(staticImport);
      expect(apply, `apply.ts statically imports ${mod}`).not.toMatch(staticImport);
    }
    expect(apply).not.toMatch(/^\s*import\s+(?!type\b)[^;]*?from\s+["']\.\/backdrops["']/m);
    expect(apply).toContain('import("./backdrops")');

    const lazyWallpaper = readFileSync(join(src, "lib/ui/appearance/lazyWallpaper.ts"), "utf8");
    expect(lazyWallpaper).not.toMatch(/^\s*import\s+(?!type\b)[^;]*?from\s+["']\.\/(?:wallpaperStore|wallpaperMotion)["']/m);
    expect(lazyWallpaper).toContain('import("./wallpaperStore")');
    expect(lazyWallpaper).toContain('import("./wallpaperMotion")');

    // Only modules behind lazy SettingsModal (or other deferred appearance
    // modules) may statically import these optional appearance subsystems.
    const rules: readonly { readonly module: string; readonly allowed: ReadonlySet<string> }[] = [
      {
        module: "vscodeTheme",
        allowed: new Set(["lib/ui/appearance/themeFile.ts", "lib/components/ThemeFileSettings.svelte"]),
      },
      {
        module: "themeFile",
        allowed: new Set(["lib/components/ThemeFileSettings.svelte"]),
      },
      {
        module: "presets",
        allowed: new Set(["lib/components/ThemeGallery.svelte", "lib/components/ThemeTile.svelte"]),
      },
      {
        module: "backdrops",
        allowed: new Set([
          "lib/components/ThemeGallery.svelte",
          "lib/components/WallpaperSettings.svelte",
          "lib/ui/appearance/wallpaperMotion.ts",
        ]),
      },
      {
        module: "wallpaperStore",
        allowed: new Set(["lib/components/ThemeGallery.svelte", "lib/components/WallpaperSettings.svelte"]),
      },
      {
        module: "wallpaperMotion",
        allowed: new Set(["lib/components/WallpaperSettings.svelte"]),
      },
    ];

    for (const { module: mod, allowed } of rules) {
      const staticImport = new RegExp(`^\\s*import\\s+(?!type\\b)[^;]*?from\\s+["'][^"']*/${mod}["']`, "m");
      const offenders = files
        .map((file) => file.path.slice(src.length + 1).replace(/\\/g, "/"))
        .filter((path, index) => staticImport.test(files[index].text) && !allowed.has(path));
      expect(offenders, `unexpected static importer(s) of ${mod}`).toEqual([]);
    }
  });
});
