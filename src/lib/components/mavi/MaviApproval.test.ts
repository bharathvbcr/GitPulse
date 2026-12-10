import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ToolItem } from "../../mavi/types";

function makeTool(
  name: string,
  input: Record<string, unknown>,
  extra: Partial<NonNullable<ToolItem["approval"]>> = {},
): ToolItem {
  return {
    kind: "tool",
    id: `tool-${name}`,
    turn: 1,
    name,
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: `req-${name}`,
      state: "open",
      reason: null,
      ...extra,
    },
    background: false,
    startedAt: null,
  };
}

describe("MaviApproval structured tool previews", () => {
  it.each<[string, Record<string, unknown>, string[]]>([
    [
      "WebFetch",
      { url: "https://example.com/api", prompt: "Extract endpoints" },
      ["URL", "https://example.com/api", "Prompt", "Extract endpoints", 'aria-label="Copy URL"'],
    ],
    [
      "WebSearch",
      { query: "rust tauri ipc", allowed_domains: ["tauri.app"] },
      ["Query", "rust tauri ipc", "Allowed domains", "tauri.app", 'aria-label="Copy query"'],
    ],
    [
      "Read",
      { file_path: "/repo/src/main.ts", offset: 1, limit: 40 },
      ["File", "src/main.ts", "Range", "Lines 1–40 (40)", 'aria-label="Copy path"'],
    ],
    [
      "NotebookRead",
      { notebook_path: "/repo/notebooks/eval.ipynb", cell_id: "c2" },
      ["Notebook", "notebooks/eval.ipynb", "Cell", "c2", 'aria-label="Copy path"'],
    ],
    [
      "Grep",
      { pattern: "maviModesFor", path: "/repo/src/lib/mavi", glob: "*.ts" },
      ["Pattern", "maviModesFor", "Path", "src/lib/mavi", "Filter", "*.ts", 'aria-label="Copy pattern"'],
    ],
    [
      "Glob",
      { pattern: "**/*.svelte", path: "/repo/src" },
      ["Pattern", "**/*.svelte", "Path", "src", 'aria-label="Copy pattern"'],
    ],
    [
      "Task",
      { description: "Inspect reducer", subagent_type: "Explore", prompt: "Check onControlRequest" },
      ["Description", "Inspect reducer", "Agent", "Explore", "Prompt", "Check onControlRequest", 'aria-label="Copy prompt"'],
    ],
    [
      "Agent",
      { description: "Review diff", model: "sonnet", prompt: "Verify edge cases" },
      ["Description", "Review diff", "Model", "sonnet", "Prompt", "Verify edge cases", 'aria-label="Copy prompt"'],
    ],
    [
      "mcp__github__create_issue",
      { repo: "bharathvbcr/GitPulse", title: "Structured previews", url: "https://github.com/bharathvbcr/GitPulse" },
      ["Server", "github", "Tool", "create_issue", "Repo", "bharathvbcr/GitPulse", 'aria-label="Copy URL"'],
    ],
  ])("renders a structured preview and collapsed Raw JSON drawer for %s", (name, input, expectedSnippets) => {
    const { body } = render(MaviApproval, {
      props: {
        tool: makeTool(name, input),
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-tool-preview"');
    for (const snippet of expectedSnippets) {
      expect(body).toContain(snippet);
    }
    expect(body).toContain('data-testid="mavi-raw-json"');
    expect(body).toContain("Raw JSON");
    // Raw JSON <details> must be collapsed by default (no open attribute).
    expect(body).toMatch(/<details[^>]*data-testid="mavi-raw-json"[^>]*>/);
    expect(body).not.toMatch(/<details[^>]*\bopen\b[^>]*data-testid="mavi-raw-json"/);
    expect(body).not.toMatch(/<details[^>]*data-testid="mavi-raw-json"[^>]*\bopen\b/);
  });

  it("keeps hiddenBytes warning without rendering structured preview", () => {
    const { body } = render(MaviApproval, {
      props: {
        tool: makeTool("WebFetch", {}, { hiddenBytes: 500_000 }),
        root: "/repo",
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("too large to show safely");
    expect(body).not.toContain('data-testid="mavi-tool-preview"');
  });
});

describe("MaviApproval safe mode-switch hints", () => {
  const editTool = makeTool(
    "Edit",
    { file_path: "/repo/src/a.ts", old_string: "a\n", new_string: "b\n" },
    { suggestedModes: ["edit"] },
  );

  it("shows Switch to Edit files for edit prompts in ask mode (local and remote)", () => {
    for (const remote of [false, true]) {
      const { body } = render(MaviApproval, {
        props: {
          tool: editTool,
          root: "/repo",
          mode: "ask",
          remote,
          onAnswer: async () => {},
          onSwitchMode: async () => {},
        },
      });
      expect(body).toContain('data-testid="mavi-switch-mode-btn"');
      expect(body).toContain("Switch to Edit files");
    }
  });

  it("does not show Switch to Edit files for non-edit tools or non-ask modes", () => {
    for (const toolName of ["Bash", "WebFetch", "WebSearch", "mcp__github__create_issue"]) {
      const { body } = render(MaviApproval, {
        props: {
          tool: makeTool(toolName, { command: "ls", url: "https://example.com", query: "test" }, { suggestedModes: ["edit"] }),
          root: "/repo",
          mode: "ask",
          remote: false,
          onAnswer: async () => {},
          onSwitchMode: async () => {},
        },
      });
      expect(body).not.toContain('data-testid="mavi-switch-mode-btn"');
      expect(body).not.toContain("Switch to Edit files");
    }

    for (const mode of ["edit", "inspect", "auto_review", "preapproved", "bypass"] as const) {
      const { body } = render(MaviApproval, {
        props: {
          tool: editTool,
          root: "/repo",
          mode,
          remote: false,
          onAnswer: async () => {},
          onSwitchMode: async () => {},
        },
      });
      expect(body).not.toContain('data-testid="mavi-switch-mode-btn"');
    }
  });

  it("never offers unattended modes outside MAVI_SSH_MODES on remote threads", () => {
    for (const disallowed of [["auto_review"], ["preapproved"], ["bypass"]] as const) {
      const { body } = render(MaviApproval, {
        props: {
          tool: makeTool(
            "Edit",
            { file_path: "/repo/src/a.ts", old_string: "a\n", new_string: "b\n" },
            { suggestedModes: disallowed },
          ),
          root: "/repo",
          mode: "ask",
          remote: true,
          onAnswer: async () => {},
          onSwitchMode: async () => {},
        },
      });
      expect(body).not.toContain('data-testid="mavi-switch-mode-btn"');
      expect(body).not.toContain("Switch to Auto");
      expect(body).not.toContain("Switch to Preapproved");
      expect(body).not.toContain("Switch to Bypass");
    }
  });

  it("wires mode and onSwitchMode through MaviTimeline into MaviApproval", () => {
    const thread = emptyThread();
    thread.items.push(editTool);
    const { body } = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        mode: "ask",
        remote: true,
        onAnswer: async () => {},
        onSwitchMode: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-switch-mode-btn"');
    expect(body).toContain("Switch to Edit files");
  });
});
