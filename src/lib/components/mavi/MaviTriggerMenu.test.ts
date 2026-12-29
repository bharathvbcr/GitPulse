import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviTriggerMenu from "./MaviTriggerMenu.svelte";
import { agentSlashCommands, buildAgentModelOptions, triggerOptionId } from "../../mavi/composerTriggers";

const triggerMenuSource = readFileSync(new URL("./MaviTriggerMenu.svelte", import.meta.url), "utf8");
const composerSource = readFileSync(new URL("./MaviComposer.svelte", import.meta.url), "utf8");
const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

describe("MaviTriggerMenu", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(triggerMenuSource, { generate: "client", filename: "MaviTriggerMenu.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders inline filesError with Try again and hides empty-filter copy when @ listing fails", () => {
    const html = render(MaviTriggerMenu, {
      props: {
        listboxId: "menu",
        trigger: { kind: "@", query: "", start: 0, end: 1 },
        commands: [],
        files: [],
        filesLoading: false,
        filesError: "Couldn't read repository files.",
        agentModels: [],
        modelsLoading: false,
        selectedIndex: 0,
        onSelectCommand: vi.fn(),
        onSelectFile: vi.fn(),
        onSelectAgentModel: vi.fn(),
        onRetryFiles: vi.fn(),
        onHoverIndex: vi.fn(),
        onClose: vi.fn(),
      },
    }).body;

    expect(html).toContain('data-testid="mavi-trigger-files-error"');
    expect(html).toContain("text-warn");
    expect(html).toContain("Couldn't read repository files.");
    expect(html).toContain('data-testid="mavi-trigger-retry-files"');
    expect(html).toContain("Try again");
    expect(html).not.toContain("No matching files");
  });

  it("shows a project's command as text with what it is, and says when they couldn't be read", () => {
    const html = render(MaviTriggerMenu, {
      props: {
        listboxId: "menu",
        trigger: { kind: "/", query: "", start: 0, end: 1 },
        commands: agentSlashCommands([{ name: "deploy", description: "<img src=x> to staging", skill: true }], null),
        commandsError: "That folder does not exist.",
        files: [],
        agentModels: [],
        selectedIndex: 0,
        onSelectCommand: vi.fn(),
        onSelectFile: vi.fn(),
        onSelectAgentModel: vi.fn(),
        onHoverIndex: vi.fn(),
        onClose: vi.fn(),
      },
    }).body;
    expect(html).toContain("/deploy");
    expect(html).toContain("&lt;img src=x> to staging");
    expect(html).not.toContain("<img");
    expect(html).toMatch(/data-tone="info"[^>]*>\s*Skill/);
    expect(html).toContain("Couldn't read this repository's commands: That folder does not exist.");
  });

  it("offers the project's commands only at the start of a message, and only to Claude Code", () => {
    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).toContain("commandRoot={runsClaude ? root : null}");
    expect(newThreadSource).toContain('agent === "claude" && where === "local" ? $currentRepoPath : null');
    for (const source of [composerSource, newThreadSource]) {
      expect(source).toMatch(/let leadingSlash = \$derived\(activeTrigger\?\.kind === "\/" && !\w+\.slice\(0, activeTrigger\.start\)\.trim\(\)\);/);
      expect(source).toContain("leadingSlash ? agentCommands : []");
      expect(source).toContain("void syncProjectCommands(commandRoot, leadingSlash);");
    }
  });

  it("keeps cached files visible below the warning row when a forced refresh fails", () => {
    const html = render(MaviTriggerMenu, {
      props: {
        listboxId: "menu",
        trigger: { kind: "@", query: "app", start: 0, end: 4 },
        commands: [],
        files: ["src/app.css", "src/App.svelte"],
        filesLoading: false,
        filesError: "Permission denied",
        agentModels: [],
        modelsLoading: false,
        selectedIndex: 0,
        onSelectCommand: vi.fn(),
        onSelectFile: vi.fn(),
        onSelectAgentModel: vi.fn(),
        onRetryFiles: vi.fn(),
        onHoverIndex: vi.fn(),
        onClose: vi.fn(),
      },
    }).body;

    expect(html).toContain('data-testid="mavi-trigger-files-error"');
    expect(html).toContain("Permission denied");
    expect(html).toContain("app.css");
    expect(html).toContain("App.svelte");
    expect(html.indexOf("mavi-trigger-files-error")).toBeLessThan(html.indexOf("app.css"));
  });

  it("renders modelsError above the & list even when fallback options exist", () => {
    const fallbackModels = buildAgentModelOptions({});
    const html = render(MaviTriggerMenu, {
      props: {
        listboxId: "menu",
        trigger: { kind: "&", query: "", start: 0, end: 1 },
        commands: [],
        files: [],
        filesLoading: false,
        agentModels: fallbackModels,
        modelsLoading: false,
        modelsError: "Antigravity: Couldn't reach model catalog.",
        selectedIndex: 0,
        onSelectCommand: vi.fn(),
        onSelectFile: vi.fn(),
        onSelectAgentModel: vi.fn(),
        onRetryModels: vi.fn(),
        onHoverIndex: vi.fn(),
        onClose: vi.fn(),
      },
    }).body;

    expect(html).toContain('data-testid="mavi-trigger-models-error"');
    expect(html).toContain("text-warn");
    expect(html).toContain("Antigravity: Couldn't reach model catalog.");
    expect(html).toContain('data-testid="mavi-trigger-retry-models"');
    expect(html).toContain("Try again");
    expect(html).toContain("Claude Code");
    expect(html).toContain("Antigravity");
    expect(html.indexOf("mavi-trigger-models-error")).toBeLessThan(html.indexOf("Claude Code"));
  });

  it("retries only failed launchers with refresh=true via loadAgentModels", async () => {
    const mockInvoke = vi.fn();
    vi.doMock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => mockInvoke(...args) }));
    vi.doMock("../../platform", () => ({ isTauri: () => true }));
    vi.resetModules();

    const { get } = await import("svelte/store");
    const { agentModelCatalogs, loadAgentModels, resetAgentModelCatalogsForTests } = await import(
      "../../terminal/agentModelCatalog"
    );
    const { failedAgentCatalogLaunchers, formatAgentCatalogError } = await import("../../mavi/composerTriggers");
    resetAgentModelCatalogsForTests();

    mockInvoke.mockImplementation((cmd: string, args: { launcher: string; refresh: boolean }) => {
      if (cmd !== "cmd_agent_models") return Promise.reject(new Error(`unexpected ${cmd}`));
      if (args.launcher === "claude") {
        return Promise.resolve({
          launcher: "claude",
          models: [{ id: "opus", label: "Opus", source: "cli" }],
          listing: "known",
          command: null,
          fetched_at: 1,
          cached: false,
          skipped: 0,
          truncated: false,
          error: null,
        });
      }
      if (!args.refresh) {
        return Promise.resolve({
          launcher: "agy",
          models: [],
          listing: "listed",
          command: "agy models",
          fetched_at: 1,
          cached: false,
          skipped: 0,
          truncated: false,
          error: "agy models timed out",
        });
      }
      return Promise.resolve({
        launcher: "agy",
        models: [{ id: "gemini-2.5-pro", label: "Gemini 2.5 Pro", source: "cli" }],
        listing: "listed",
        command: "agy models",
        fetched_at: 2,
        cached: false,
        skipped: 0,
        truncated: false,
        error: null,
      });
    });

    await Promise.all([loadAgentModels("claude"), loadAgentModels("agy")]);
    const afterInitial = get(agentModelCatalogs);
    expect(formatAgentCatalogError(afterInitial)).toBe("Antigravity: agy models timed out");
    expect(failedAgentCatalogLaunchers(afterInitial)).toEqual(["agy"]);

    mockInvoke.mockClear();
    for (const launcher of failedAgentCatalogLaunchers(afterInitial)) {
      await loadAgentModels(launcher, true);
    }

    expect(mockInvoke).toHaveBeenCalledTimes(1);
    expect(mockInvoke).toHaveBeenCalledWith("cmd_agent_models", { launcher: "agy", refresh: true });
    expect(formatAgentCatalogError(get(agentModelCatalogs))).toBeNull();
  });

  it("preserves textarea focus on retry button mousedown and wires both composers", () => {
    const retrySectionMatches = triggerMenuSource.match(/data-testid="mavi-trigger-retry-(?:files|models)"[\s\S]*?onmousedown=\{\(e\) => e\.preventDefault\(\)\}/g);
    expect(retrySectionMatches).toHaveLength(2);

    for (const source of [composerSource, newThreadSource]) {
      expect(source).toContain("createRepoFileTriggerLoader");
      expect(source).toContain("formatAgentCatalogError");
      expect(source).toContain("failedAgentCatalogLaunchers");
      expect(source).toContain("loadAgentModels(launcher, true)");
      expect(source).toContain('describeError(err, "files")');
      expect(source).toContain("onRetryFiles=");
      expect(source).toContain("onRetryModels=");
    }
  });

  it("leaves every key of an IME composition alone before the trigger menu reads it", () => {
    for (const source of [composerSource, newThreadSource]) {
      const start = source.indexOf("function onKeydown(event: KeyboardEvent) {");
      const handler = source.slice(start, source.indexOf("\n  }\n", start));
      const guard = handler.indexOf("if (event.isComposing || event.keyCode === 229) return;");
      expect(guard).toBeGreaterThan(-1);
      expect(guard).toBeLessThan(handler.indexOf("event.key"));
      expect(guard).toBeLessThan(handler.indexOf("if (activeTrigger)"));
    }
  });
});

describe("what a screen reader is told about the trigger menu", () => {
  const menu = (trigger: { kind: "/" | "@" | "&"; query: string; start: number; end: number }) =>
    render(MaviTriggerMenu, {
      props: {
        trigger,
        listboxId: "menu",
        commands: agentSlashCommands([
          { name: "deploy", description: "", skill: false },
          { name: "review", description: "", skill: true },
        ], null),
        files: ["a.ts", "b.ts"],
        agentModels: buildAgentModelOptions({}).slice(0, 2),
        selectedIndex: 1,
        onSelectCommand: vi.fn(),
        onSelectFile: vi.fn(),
        onSelectAgentModel: vi.fn(),
        onHoverIndex: vi.fn(),
        onClose: vi.fn(),
      },
    }).body;

  it("gives the list and each option the ids the message box names", () => {
    for (const kind of ["/", "@", "&"] as const) {
      const html = menu({ kind, query: "", start: 0, end: 1 });
      expect(html).toMatch(/<div id="menu"[^>]*role="listbox"/);
      const options = [...html.matchAll(/<button[^>]*role="option"[^>]*>/g)].map((m) => m[0]);
      expect(options.map((o) => /\bid="([^"]*)"/.exec(o)?.[1])).toEqual([triggerOptionId("menu", 0), triggerOptionId("menu", 1)]);
      expect(options[1]).toContain('aria-selected="true"');
    }
  });

  it("makes both message boxes a combobox while the menu is open, and a plain text box otherwise", () => {
    for (const [source, count, index] of [
      [composerSource, "itemCount", "effectiveSelectedIndex"],
      [newThreadSource, "menuCount", "activeMenuIndex"],
    ]) {
      expect(source).toContain("listboxId={triggerListId}");
      expect(source).toContain('role={activeTrigger ? "combobox" : undefined}');
      expect(source).toContain("aria-expanded={activeTrigger ? true : undefined}");
      expect(source).toContain("aria-controls={activeTrigger ? triggerListId : undefined}");
      expect(source).toContain(
        `aria-activedescendant={activeTrigger && ${count} > 0 ? triggerOptionId(triggerListId, ${index}) : undefined}`,
      );
    }
  });
});

describe("keyboard focus in Manvi's portalled dialogs", () => {
  const read = (name: string) => readFileSync(new URL(`./${name}.svelte`, import.meta.url), "utf8");

  it("moves focus into every dialog popover, onto the current choice where there is one", () => {
    for (const name of ["MaviModePicker", "MaviNewThread", "MaviCustomizePopover", "MaviShareContext"]) {
      expect(read(name), name).toContain("dialogKeyboard:");
    }
    expect(read("MaviModePicker")).toContain('panel.querySelector<HTMLElement>(`[data-mode="${modeInfo.id}"]`)');
  });

  it("puts focus back once after a mode is chosen, when its trigger can take it", () => {
    const source = read("MaviModePicker");
    const pick = source.slice(source.indexOf("async function pick("), source.indexOf("async function confirmBypass("));
    const sending = pick.slice(pick.indexOf("submitting = true;"));
    expect(sending).toMatch(/submitting = false;\s*returnFocus\(\);/);
    // The one direct call is the branch that sends nothing.
    expect(pick.match(/restoreFocusTo\(/g)).toHaveLength(1);
  });

  it("puts focus back on the agent pill after each choice that closes its dialog", () => {
    const source = read("MaviNewThread");
    expect(source.match(/openPopover = null;\s*restoreFocusTo\(agentTriggerEl\);/g)).toHaveLength(3);
  });
});

describe("MaviTriggerMenu grouped sections and origin badges", () => {
  it("renders Built-in Actions, Project Commands, and Skills sections with origin badges", async () => {
    const { filterSlashCommands, orderSlashCommandsForMenu } = await import("../../mavi/composerTriggers");
    const agentItems = agentSlashCommands(
      [
        { name: "deploy", description: "Deploy to prod", skill: false, source: "repo" },
        { name: "review-pr", description: "Review PR", skill: true, source: "user" },
      ],
      {
        slashCommands: ["deploy"],
        skills: ["playwright:browse"],
        plugins: [{ name: "playwright", source: null, version: null }],
      },
    );
    const commands = orderSlashCommandsForMenu(
      filterSlashCommands("", { inThread: true, working: false }, agentItems),
    );
    const html = render(MaviTriggerMenu, {
      props: {
        listboxId: "menu",
        trigger: { kind: "/", query: "", start: 0, end: 1 },
        commands,
        files: [],
        agentModels: [],
        selectedIndex: 0,
        onSelectCommand: vi.fn(),
        onSelectFile: vi.fn(),
        onSelectAgentModel: vi.fn(),
        onHoverIndex: vi.fn(),
        onClose: vi.fn(),
      },
    }).body;

    expect(html).toContain('data-testid="mavi-trigger-group-actions"');
    expect(html).toContain("Built-in Actions");
    expect(html).toContain('data-testid="mavi-trigger-group-commands"');
    expect(html).toContain("Project Commands");
    expect(html).toContain('data-testid="mavi-trigger-group-skills"');
    expect(html).toContain("Skills");
    expect(html).toContain("/mcp");
    expect(html).toContain('data-origin="repo"');
    expect(html).toContain('data-origin="user"');
    expect(html).toContain('data-origin="plugin"');
  });
});
