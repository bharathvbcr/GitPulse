import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// Commands and query behavior now live in the typed palette modules; preserve
// these entry-point contracts across the component and its canonical owners.
const source = ["CommandPalette.svelte", "../palette/catalog.ts", "../palette/model.ts"]
  .map(path => readFileSync(join(dirname(fileURLToPath(import.meta.url)), path), "utf8")).join("\n");

describe("CommandPalette", () => {
  // Rendered in harness/paletteChecks.js: "fuzzy aliases find Quick Commit",
  // "clean-tree Quick Commit explains why it cannot run", "follow-on prompts
  // receive focus after the palette closes"; the ? help, : symbol, :: workspace,
  // @ branch and # commit modes are each typed and driven there.
  it("supports match highlighting and frecency tracking", () => {
    expect(source).toContain("highlightMatches");
    expect(source).toContain("readFrecency");
    expect(source).toContain("recordFrecency");
  });

  // Behaviour is driven in harness/paletteChecks.js ("a remote branch row
  // keeps its remote"): a remote row carries `origin/x`, and the palette
  // sends `origin/x` as BranchList does; the backend maps it to the local
  // tracking branch. Sending `x` would answer with any local `x`, even one
  // tracking a different remote.
  it("checks out a remote branch row by its remote-qualified name", () => {
    expect(source).toContain("repoStore.checkoutBranch(checkoutNameFor(branch))");
    expect(source).not.toContain("repoStore.checkoutBranch(branch.name)");
  });

  // The view bar's field is on Fleet, Agents and Tasks too. Running a file,
  // branch, commit or symbol there must bring the repository page back; the
  // single hook is run(), keyed by the mode the result was listed under, and it
  // fires only after the action succeeded.
  it("brings the repository page back after a file, branch, commit or symbol result runs", () => {
    expect(source).toContain("const lands = modeLandsOnRepositoryPage(mode);");
    const action = source.indexOf("const result = await command.action();");
    const failure = source.indexOf("if (failure) {", action);
    const land = source.indexOf("if (lands) showRepositoryPage();", action);
    expect(action).toBeGreaterThan(-1);
    expect(land).toBeGreaterThan(failure);
    expect(source).toContain('interfaceStore.setGlobalSurface("repository")');
  });

  it("exposes Settings and MCP setup as commands", () => {
    expect(source).toContain('id: "settings"');
    expect(source).toContain('id: "mcp_setup"');
    expect(source).toContain("waylode:open-settings");
    expect(source).toContain("MCP 2.0");
  });

  it("renders LanguageLogo for symbol and file hits", () => {
    expect(source).toContain("LanguageLogo");
    expect(source).toContain("filePath={cmd.filePath}");
  });

  it("offers commands to move the active repository tab", () => {
    expect(source).toContain('id: "move_tab_left"');
    expect(source).toContain('id: "move_tab_right"');
    expect(source).toContain("Move repository tab left");
    expect(source).toContain("Move repository tab right");
    expect(source).toContain("repoStore.moveTabBy");
  });

  it("points help at Map docs / link candidates", () => {
    expect(source).toContain("help_map_docs");
    expect(source).toContain("cross-repository link candidates");
  });

  it("keeps the hint footer unpainted so glass cannot composite a black bar", () => {
    const footer = source.match(/\.palette-footer \{([^}]*)\}/)?.[1];
    expect(footer).toBeDefined();
    expect(footer).not.toMatch(/background(?:-color)?:/);
    expect(source).not.toMatch(/background:\s*var\(--color-background\)/);
  });

  it("resets paging without tracking the page/highlight writes", () => {
    const start = source.indexOf("void query; void repoPath");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, start + 220);
    expect(effect).toContain("untrack(() => {");
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(effect.indexOf("page = 0"));
    expect(effect).toContain("highlighted = 0");
    expect(effect).toContain("actionError = null");
    expect(effect).toContain("actionNotice = null");
  });

  it("keeps the path visible with an Active badge and surfaces inline feedback for disabled commands", () => {
    expect(source).toContain("cmd.badge ? (cmd.description ?? cmd.disabledReason ?? cmd.category)");
    expect(source).toContain('badge: tab.isActive ? "Active" : undefined');
    expect(source).toContain("actionNotice = command.disabledReason");
    expect(source).toContain("data-palette-notice");
    expect(source).toContain("data-palette-badge");
  });

  it("renders all eight palette mode chips in a two-row grid without horizontal scrolling", () => {
    expect(source).toContain('grid-template-columns:repeat(4, minmax(0, 1fr))');
    expect(source).not.toContain("overflow-x:auto");
    expect(source).toContain('"commands", "files", "symbols", "workspace"');
    expect(source).toContain('"repositories", "branches", "commits", "help"');
  });

  it("exposes an inline Rank by relevance toggle for Workspace mode without requiring trailing ~", () => {
    expect(source).toContain('data-testid="palette-semantic-toggle"');
    expect(source).toContain("Rank by relevance");
    expect(source).toContain('mode === "workspace" && (parsed.semantic || semanticToggle)');
  });

  it("reveals target lines and switches to Edit lens for symbol and workspace hits", () => {
    const selectFn = source.slice(
      source.indexOf("function selectFile("),
      source.indexOf("async function openWorkspaceHit("),
    );
    expect(selectFn).toContain("requestReveal(path, line)");
    expect(selectFn).toContain('setEditorLens("edit")');
    expect(selectFn.indexOf("requestReveal(path, line)")).toBeLessThan(
      selectFn.indexOf("repoStore.selectFilePath(path)"),
    );
    expect(source).toContain("selectFile(hit.file_path, hit.span_start_line)");
    expect(source).toContain("openWorkspaceHit(root, hit.file_path, hit.span_start_line)");
  });

  it("opens Files (/) on Cmd/Ctrl+P and Symbols (:) on Cmd/Ctrl+Shift+S with shell/modal guards", () => {
    const handler = source.slice(
      source.indexOf("function handleKeyDown("),
      source.indexOf("if (!isOpen) return;"),
    );
    // The chords are resolved through the unified keymap, so a rebinding
    // moves them; the handler only answers the resolved action.
    const keymap = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../stores/keymapStore.ts"),
      "utf8",
    );
    expect(keymap).toContain('"CmdOrCtrl+P": "palette.quick_open"');
    expect(keymap).toContain('"CmdOrCtrl+Shift+S": "palette.symbols"');
    // ⌘⇧O stays the native File menu's Clone Repository.
    expect(keymap).toContain('"CmdOrCtrl+Shift+O": "repo.clone"');
    expect(handler).toContain('paletteAction === "palette.quick_open"');
    expect(handler).toContain('requestOpen("/")');
    expect(handler).toContain('paletteAction === "palette.symbols"');
    expect(handler).not.toContain('key === "o"');
    expect(handler).toContain('requestOpen(":")');
    expect(handler).toContain("if (shellOwnsKey(event)) return;");
    expect(handler).toContain("if (modalOccupied()) return;");
  });
});
