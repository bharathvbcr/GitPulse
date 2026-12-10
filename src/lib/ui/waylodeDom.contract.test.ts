import { readFileSync } from "node:fs";
import { relative, resolve, sep } from "node:path";
import { describe, expect, it } from "vitest";
import { svelteFiles } from "../stores/sourceScan";

const ROOT = resolve(import.meta.dirname, "../../..");

function read(rel: string): string {
  return readFileSync(resolve(ROOT, rel), "utf8");
}

describe("Waylode DOM moddability and protected contracts", () => {
  it("stamps data-waylode-moddable and stable region hooks on major chrome regions", () => {
    const app = read("src/App.svelte");
    const statusBar = read("src/lib/components/StatusBar.svelte");
    const viewBar = read("src/lib/components/ViewBar.svelte");
    const sidebar = read("src/lib/components/Sidebar.svelte");
    const dock = read("src/lib/components/TerminalDock.svelte");

    expect(app).toContain('data-waylode-moddable="true"');
    expect(app).toContain('data-waylode-region="titlebar"');
    expect(app).toContain('data-waylode-region="workspace"');
    expect(app).toContain('data-waylode-view={$repoStore.activeTab}');
    expect(app).toContain('data-waylode-section={$repoStore.viewSections[$repoStore.activeTab] ?? ""}');

    expect(statusBar).toContain('data-waylode-moddable="true"');
    expect(statusBar).toContain('data-waylode-region="statusbar"');

    expect(viewBar).toContain('data-waylode-moddable="true"');
    expect(viewBar).toContain('data-waylode-region="viewbar"');

    expect(sidebar).toContain('data-waylode-moddable="true"');
    expect(sidebar).toContain('data-waylode-region="sidebar"');

    expect(dock).toContain('data-waylode-moddable="true"');
    expect(dock).toContain('data-waylode-region="terminal-dock"');
  });

  it("places PromptModal inside a sibling [data-waylode-protected='true'] boundary, never inside a moddable ancestor", () => {
    const app = read("src/App.svelte");
    const protectedBlock = app.slice(
      app.indexOf('<div data-waylode-protected="true"'),
      app.indexOf("<Splash />"),
    );
    expect(protectedBlock).toContain("<PromptModal />");
    expect(protectedBlock).not.toContain('data-waylode-moddable="true"');
  });

  // The port once deleted this plumbing as dead code; it was put back because
  // src/App.test.ts requires CodeStackViewer to stay a lazy chunk, and
  // WorkspaceView still renders it for a restored "stack" section.
  it("keeps CodeStackViewer a lazily loaded chunk wired through WorkspaceView", () => {
    const app = read("src/App.svelte");
    const ws = read("src/lib/components/WorkspaceView.svelte");
    expect(app).toContain("const loadCodeStackViewer = () => import(");
    expect(app).toContain("loadStack={loadCodeStackViewer}");
    expect(ws).toContain("loadStack");
  });
});

describe("recovery doors are outside what a mod can style", () => {
  /** The opening tag that contains `anchor` in `source`. */
  function tagAround(source: string, anchor: string): string {
    const at = source.indexOf(anchor);
    expect(at, "anchor not found: " + anchor).toBeGreaterThan(-1);
    const start = source.lastIndexOf("<", at);
    const end = source.indexOf(">", at);
    return source.slice(start, end + 1);
  }

  it("marks the palette, shortcuts and Diagnostics buttons, which sit inside moddable regions, as protected", () => {
    const statusBar = read("src/lib/components/StatusBar.svelte");
    const app = read("src/App.svelte");
    for (const [source, anchor] of [
      [statusBar, 'data-tour="palette"'],
      [statusBar, "onclick={openShortcuts}"],
      [app, 'badgedIconLabel("Open Diagnostics"'],
    ] as const) {
      expect(tagAround(source, anchor), anchor).toContain('data-waylode-protected="true"');
    }
  });

  it("gives protected elements their own opaque colours, so a coloured region cannot hide their label", () => {
    const css = read("src/app.css");
    expect(css).toMatch(
      /\[data-waylode-protected="true"\]\s*\{[^}]*background-color: rgb\(var\(--c-surface\)\)[^}]*color: rgb\(var\(--c-text\)\)/,
    );
  });

  it("keeps every modal and the palette outside every moddable region", () => {
    for (const file of [
      "src/lib/components/SettingsModal.svelte",
      "src/lib/components/ShortcutsModal.svelte",
      "src/lib/components/CommandPalette.svelte",
      "src/lib/components/DiagnosticsModal.svelte",
      "src/lib/components/PromptModal.svelte",
    ]) {
      expect(read(file), file).not.toContain("data-waylode-moddable");
    }
    // Moddable regions are a reviewed list: a new one must be added here, and its
    // recovery doors checked above, in the same change.
    const allowed = new Set([
      "src/App.svelte",
      "src/lib/components/StatusBar.svelte",
      "src/lib/components/ViewBar.svelte",
      "src/lib/components/TerminalDock.svelte",
      "src/lib/components/Sidebar.svelte",
    ]);
    // Read in-process: CI runners have no ripgrep, and the list must not
    // depend on what tools a machine happens to have.
    const files = svelteFiles(resolve(ROOT, "src"))
      .filter((path) => readFileSync(path, "utf8").includes('data-waylode-moddable="true"'))
      .map((path) => relative(ROOT, path).split(sep).join("/"));
    // The scan reached the regions it must find, so an empty walk cannot pass.
    expect(files).toEqual(expect.arrayContaining([...allowed]));
    for (const file of files) expect(allowed.has(file), file + " is a new moddable region").toBe(true);
  });

  it("mounts the dialogs in App.svelte after the header and inside no moddable element", () => {
    const app = read("src/App.svelte");
    const protectedAt = app.indexOf('<div data-waylode-protected="true"');
    expect(protectedAt).toBeGreaterThan(-1);
    for (const mount of ["<SettingsModal", "<ShortcutsModal"]) {
      const at = app.indexOf(mount);
      if (at === -1) continue;
      // Not between a moddable opening tag and its region's end: a moddable
      // element in App.svelte is the header, the workspace main, and the surfaces.
      const before = app.slice(0, at);
      const lastModdable = before.lastIndexOf('data-waylode-moddable="true"');
      const closers = (before.slice(lastModdable).match(/<\/(header|main)>/g) ?? []).length;
      expect(closers, mount + " must come after its preceding moddable region closes").toBeGreaterThan(0);
    }
  });
});

describe("the Mods consent card", () => {
  const pane = read("src/lib/components/settings/ModsSettingsSection.svelte");
  it("shows the whole CSS in a scrollable read-only block, not a preview", () => {
    expect(pane).toContain("mod.sanitizedCss");
    expect(pane).not.toContain("cssPreview");
    expect(pane).toMatch(/<pre[^>]*overflow-auto[^>]*font-mono/s);
  });
  it("re-reads the mod before approving and refuses a changed one", () => {
    expect(pane).toContain("unchangedSinceShown(mod, fresh)");
    expect(pane).toContain("MOD_CHANGED_MESSAGE");
    expect(pane).not.toContain("approveConsent(");
  });
  it("tells the person when the saved approvals could not be read", () => {
    expect(pane).toContain("$modStore.stateError");
  });
});

describe("the protected rule resets every inheritable property a mod may set", () => {
  const rust = readFileSync(resolve(ROOT, "src-tauri/src/mods/css_sanitizer.rs"), "utf8");
  const body = rust.slice(rust.indexOf("fn property_allowed"));
  const literals = body.slice(body.indexOf("matches!("), body.indexOf(") {", body.indexOf("matches!(")));
  const allowed = [...literals.matchAll(/"([a-z-]+)"/g)].map((m) => m[1]).slice(1);
  const INHERITED = new Set([
    "color",
    "text-shadow",
    "accent-color",
    "caret-color",
    "font-family",
    "font-weight",
    "font-style",
    "letter-spacing",
    "line-height",
  ]);
  const NOT_INHERITED = new Set([
    "background",
    "background-color",
    "border-color",
    "border-radius",
    "border-width",
    "border-style",
    "outline-color",
    "box-shadow",
    "text-decoration-color",
    "padding",
    "gap",
  ]);

  it("reads the sanitizer's plain-name allowlist", () => {
    expect(allowed).toContain("font-family");
    expect(allowed.length).toBeGreaterThan(15);
  });

  it("makes every newly allowed property say whether it inherits", () => {
    const unclassified = allowed.filter((p) => !INHERITED.has(p) && !NOT_INHERITED.has(p));
    expect(unclassified, "classify these in INHERITED or NOT_INHERITED").toEqual([]);
  });

  it("declares each inheritable allowed property on [data-waylode-protected]", () => {
    const css = read("src/app.css");
    const start = css.indexOf('[data-waylode-protected="true"] {');
    const rule = css.slice(start, css.indexOf("}", start));
    const missing = allowed.filter((p) => INHERITED.has(p) && !new RegExp("\\b" + p + ":").test(rule));
    expect(missing).toEqual([]);
    expect(rule).not.toMatch(/:\s*initial\b/);
    expect(rule).toMatch(/background-color: rgb\(var\(--c-surface\)\)/);
  });

  it("preserves opaque semantic tones and button variants on [data-waylode-protected]", () => {
    const css = read("src/app.css");
    for (const pattern of [
      /\[data-waylode-protected="true"\]:is\(\[data-tone="warn"\], \.text-warn\)/,
      /\[data-waylode-protected="true"\]:is\(\[data-tone="danger"\], \.text-danger\)/,
      /\[data-waylode-protected="true"\]:is\(\[data-tone="ok"\], \.text-ok\)/,
      /\[data-waylode-protected="true"\]\[data-variant="primary"\]/,
      /\[data-waylode-protected="true"\]\[data-variant="danger"\]/,
    ]) {
      expect(css, String(pattern)).toMatch(pattern);
    }
  });
});

describe("agent supervision controls are protected from mod CSS", () => {
  function tagAround(source: string, anchor: string): string {
    const scriptEnd = source.lastIndexOf("</script>");
    const markup = scriptEnd === -1 ? source : source.slice(scriptEnd);
    const at = markup.indexOf(anchor);
    expect(at, "anchor not found: " + anchor).toBeGreaterThan(-1);
    const start = markup.lastIndexOf("<", at);
    const end = markup.indexOf(">", at);
    return markup.slice(start, end + 1);
  }

  it("marks every supervision surface with data-waylode-protected='true'", () => {
    const checks: ReadonlyArray<readonly [string, string]> = [
      ["src/lib/components/mavi/MaviApproval.svelte", 'class="mavi-approval gp-card overflow-hidden"'],
      ["src/lib/components/mavi/MaviQuestion.svelte", 'class="mavi-question gp-card"'],
      ["src/lib/components/HarnessBadge.svelte", "data-manvi-chip"],
      ["src/lib/components/HarnessBadge.svelte", "title={verdictTitle}"],
      ["src/lib/components/HostLoadSegment.svelte", "data-host-load-trigger"],
      ["src/lib/components/TerminalSession.svelte", "data-terminal-acknowledge"],
      ["src/lib/components/AgentDecisions.svelte", 'class="agent-decisions gp-card"'],
      ["src/lib/components/StatusBar.svelte", "title={describeWatch(watchState)}"],
      ["src/lib/components/StatusBar.svelte", 'data-testid="status-unavailable"'],
      ["src/lib/components/StatusBar.svelte", "onclick={openConflicts}"],
    ];
    for (const [file, anchor] of checks) {
      const tag = tagAround(read(file), anchor);
      expect(tag, `${file} (${anchor})`).toMatch(/data-waylode-protected=(\{"true"\}|"true"|\{inline \? "true" : undefined\})/);
    }
  });

  it("keeps PROTECTED_SELECTOR_TOKENS in css_sanitizer.rs aligned with supervision component hooks", () => {
    const rust = read("src-tauri/src/mods/css_sanitizer.rs");
    const blockStart = rust.indexOf("const PROTECTED_SELECTOR_TOKENS");
    expect(blockStart).toBeGreaterThan(-1);
    const blockEnd = rust.indexOf("];", blockStart);
    const tokens = new Set(
      [...rust.slice(blockStart, blockEnd).matchAll(/"([^"]+)"/g)].map((m) => m[1]),
    );

    const supervisionHooks: ReadonlyArray<readonly [string, string]> = [
      ["manvi", "src/lib/components/HarnessBadge.svelte"],
      ["host-load", "src/lib/components/HostLoadSegment.svelte"],
      ["mavi-approval", "src/lib/components/mavi/MaviApproval.svelte"],
      ["mavi-question", "src/lib/components/mavi/MaviQuestion.svelte"],
      ["agent-decisions", "src/lib/components/AgentDecisions.svelte"],
      ["terminal-acknowledge", "src/lib/components/TerminalSession.svelte"],
      ["bypass-acknowledge", "src/lib/components/TerminalSession.svelte"],
      ["bypass-decline", "src/lib/components/TerminalSession.svelte"],
      ["status-unavailable", "src/lib/components/StatusBar.svelte"],
      ["data-tone", "src/lib/components/HarnessBadge.svelte"],
      ["data-variant", "src/lib/components/mavi/MaviApproval.svelte"],
    ];

    for (const [token, file] of supervisionHooks) {
      expect(tokens.has(token), `missing PROTECTED_SELECTOR_TOKENS entry: ${token}`).toBe(true);
      expect(read(file), `${file} should still define hook '${token}'`).toContain(token);
    }
  });
});
