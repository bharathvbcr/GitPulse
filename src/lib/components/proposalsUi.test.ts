import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { compile } from "svelte/compiler";
import TaskRefine from "./TaskRefine.svelte";
import { refineResult } from "../workbench/proposals";
import { refine, task } from "../workbench/proposals.fixtures";
import type { Task } from "../workbench/client";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const here = dirname(fileURLToPath(import.meta.url));

describe("TaskRefine renders", () => {
  const shown = (over: Record<string, unknown> = {}, t: Task = task) =>
    render(TaskRefine, {
      props: {
        task: t,
        repositoryPath: "/r",
        onApplied: () => {},
        initial: refineResult(refine(over)),
      },
    }).body;
  it("shows criteria as additions, already-present ones as such, and applies nothing by itself", () => {
    const body = shown();
    expect(body).toContain("+ Exports CSV");
    expect(body).toContain("already on the task");
    expect(body).toContain("Apply selected");
    expect(body).toContain("Indexer");
    // Criteria start chosen; splits create tasks and duplicates link one, so they wait for a choice.
    expect(body).toMatch(/data-testid="task-refine-part-acceptance_criteria"[^>]*checked/);
    expect(body).not.toMatch(/data-testid="task-refine-part-split_into"[^>]*checked/);
    expect(body).not.toMatch(/data-testid="task-refine-part-duplicate_of"[^>]*checked/);
    expect(body).toContain("were dropped");
  });
  it("offers 'apply anyway' only after the host held a split, and never before", () => {
    const body = shown();
    expect(body).not.toContain("task-refine-related");
    expect(readFileSync(join(here, "TaskRefine.svelte"), "utf8")).toMatch(
      /task-refine-apply-anyway[\s\S]*apply\(held!\.splits\.flatMap/,
    );
  });
  it("a task that moved since the proposal disables Apply and says to ask again", () => {
    const body = shown({}, { ...task, revision: 5 });
    expect(body).toContain("task-refine-stale");
    expect(body).toMatch(/data-testid="task-refine-apply"[^>]*disabled/);
  });
  it("an ungrounded proposal is not presented as grounded", () => {
    const body = shown({
      grounding: {
        status: "unavailable",
        reason: "the index is not built",
        index_fresh: false,
        symbols: [],
      },
    });
    expect(body).toContain("Not grounded in the code: the index is not built");
    expect(body).not.toContain("Grounded in the code index");
  });
  it("unsaved edits disable applying, not only asking: an apply would replace the draft", () => {
    const body = render(TaskRefine, {
      props: {
        task,
        repositoryPath: "/r",
        disabled: true,
        onApplied: () => {},
        initial: refineResult(refine()),
      },
    }).body;
    expect(body).toMatch(/data-testid="task-refine-apply"[^>]*disabled/);
    expect(body).toContain("Save or discard your edits first.");
    // The same proposal with a saved task is applicable.
    expect(shown()).not.toMatch(/data-testid="task-refine-apply"[^>]*disabled/);
  });
  it("a locked acceptance_criteria part is shown locked and is not pre-ticked", () => {
    const body = shown({}, { ...task, locked_fields: ["acceptance_criteria"] });
    expect(body).toMatch(/data-testid="task-refine-part-acceptance_criteria"[^>]*disabled/);
    expect(body).not.toMatch(/data-testid="task-refine-part-acceptance_criteria"[^>]*checked/);
    expect(body).toContain("Locked on this task.");
    // Nothing is selectable, so there is nothing to apply.
    expect(body).toMatch(/data-testid="task-refine-apply"[^>]*disabled/);
  });
  it("unsaved edits disable asking", () => {
    expect(
      render(TaskRefine, {
        props: { task, repositoryPath: "/r", disabled: true, onApplied: () => {} },
      }).body,
    ).toMatch(/data-testid="task-refine-ask"[^>]*disabled/);
  });
  it("ticking a part is not an edit of the task: its input and change events stay inside the refine section", () => {
    // TaskEditor marks the sheet dirty on any input or change that bubbles to
    // its form, and passes `dirty` as `disabled`. A part checkbox whose change
    // reached the form disabled Apply the moment it was ticked, so a split could
    // never be applied from the sheet.
    const editor = readFileSync(join(here, "TaskEditor.svelte"), "utf8");
    const editorForm = /<form[\s\S]*?id="task-editor-form-[\s\S]*?\n\s*>/.exec(editor)?.[0] ?? "";
    expect(editorForm).toMatch(/onchange=\{markDirty\}/);
    // The handler's one exemption is a staging box marked data-ephemeral; every
    // other change, a refine checkbox included, would still mark the sheet.
    const markDirty =
      /function markDirty\(event: Event\) \{[\s\S]*?\n {2}\}/.exec(editor)?.[0] ?? "";
    expect(markDirty).toMatch(/closest\("\[data-ephemeral\]"\)\) return;\s*dirty = true;/);
    expect(readFileSync(join(here, "TaskRefine.svelte"), "utf8")).not.toMatch(/data-ephemeral/);
    const root =
      /^<section\s+class="refine"[\s\S]*?\n>/m.exec(
        readFileSync(join(here, "TaskRefine.svelte"), "utf8"),
      )?.[0] ?? "";
    expect(root).toMatch(/oninput=\{\(event\) => event\.stopPropagation\(\)\}/);
    expect(root).toMatch(/onchange=\{\(event\) => event\.stopPropagation\(\)\}/);
  });
});

describe("glass that floats over content is blurred", () => {
  const read = (file: string) => readFileSync(join(here, file), "utf8");
  // `gp-glass` alone paints a 40-58% fill and no blur (`app.css`: only
  // `.gp-menu`, `shadow-float` and `shadow-pop` are filtered). A surface in the
  // flow of the page sits on the shell's smooth field, where that is the design;
  // one that overlays other content needs the float tier or it is see-through.
  // Every user is listed: a new one must be placed in one of the two groups.
  const FLOAT_TIER = [
    "TaskMergeDialog.svelte",
    "QuickEnhanceSheet.svelte",
    "TaskHandoffSheet.svelte",
    "TaskActionDialog.svelte",
    "NativeNotificationBridgeView.svelte",
    "LeaderHud.svelte",
  ];
  const IN_FLOW = [
    "App.svelte",
    "StatusPopover.svelte",
    "TaskBoard.svelte",
    "StatusBar.svelte",
    "AttentionInbox.svelte",
    "RepoTabBar.svelte",
    "ViewBar.svelte",
    "TaskEditor.svelte",
    "TaskArchive.svelte",
    "Sidebar.svelte",
    "WorkspaceEditor.svelte",
  ];
  // Every `.svelte` file under src/ that names gp-glass, as a root-relative
  // path with `/` separators. Read with node:fs rather than a search tool the
  // CI runners do not have.
  const glassUsers = (root: string, dir = "src"): string[] =>
    readdirSync(join(root, dir), { withFileTypes: true }).flatMap((entry) => {
      const path = `${dir}/${entry.name}`;
      if (entry.isDirectory()) return glassUsers(root, path);
      return entry.name.endsWith(".svelte") &&
        readFileSync(join(root, path), "utf8").includes("gp-glass")
        ? [path]
        : [];
    });
  it("every gp-glass user is either float-tier or in the page's flow", () => {
    const root = join(here, "../../..");
    const files = glassUsers(root);
    expect(files.length).toBeGreaterThan(10);
    for (const file of files) {
      const name = file.split("/").pop()!;
      expect(
        [...FLOAT_TIER, ...IN_FLOW].includes(name),
        `${file} uses gp-glass: add it to FLOAT_TIER (and give it shadow-float) or IN_FLOW (it must not overlay content)`,
      ).toBe(true);
    }
  });
  it("adversarial: a gp-glass element positioned out of the flow carries the float tier, in whichever group its file is", () => {
    // The file-level lists miss an overlay added to an in-flow file. Positioned
    // by a Tailwind utility, by one of its own classes in the file's style, or
    // portaled out of its parent: any of those lays it over other content.
    const root = join(here, "../../..");
    const files = glassUsers(root);
    const offenders: string[] = [];
    for (const file of files) {
      const source = readFileSync(join(root, file), "utf8");
      const css = source.split("<style>")[1] ?? "";
      for (const tag of source.matchAll(/<[a-z][^>]*\bclass="([^"]*\bgp-glass\b[^"]*)"[^>]*>/g)) {
        const classes = tag[1]!.split(/\s+/).filter(Boolean);
        const positioned =
          classes.some((c) => c === "absolute" || c === "fixed") ||
          /use:portal/.test(tag[0]) ||
          classes.some(
            (c) =>
              /^[a-z][\w-]*$/.test(c) &&
              new RegExp(`(^|[\\s,}])\\.${c}\\s*\\{[^}]*position:\\s*(absolute|fixed)`).test(css),
          );
        if (positioned && !classes.some((c) => c === "shadow-float" || c === "shadow-pop"))
          offenders.push(`${file}: ${tag[1]}`);
      }
    }
    expect(offenders).toEqual([]);
  });
  it.each(FLOAT_TIER)("%s: each gp-glass element also carries the float tier", (file) => {
    const tags = [...read(file).matchAll(/class="([^"]*\bgp-glass\b[^"]*)"/g)].map((m) => m[1]!);
    expect(tags.length).toBeGreaterThan(0);
    for (const classes of tags) expect(classes, classes).toMatch(/shadow-(float|pop)/);
  });
  it.each([
    "TaskBoard.svelte",
    "TaskArchive.svelte",
    "AttentionInbox.svelte",
    "TaskEditor.svelte",
    "WorkspaceEditor.svelte",
  ])("%s: its gp-glass panels never overlay content", (file) => {
    const css = read(file).split("<style>")[1] ?? "";
    expect(css).not.toMatch(
      /\.(archive|inbox|task-editor|workspace-editor|navigator|selection|undo-strip)\s*\{[^}]*position:\s*(absolute|fixed)/,
    );
  });
});

describe("TaskRefine compiles and is mounted in the task editor", () => {
  it("TaskRefine compiles", () => {
    const { warnings } = compile(readFileSync(join(here, "TaskRefine.svelte"), "utf8"), {
      generate: "client",
      filename: "TaskRefine.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });
  it("TaskEditor hosts refine in the assist section", () => {
    expect(readFileSync(join(here, "TaskEditor.svelte"), "utf8")).toContain("<TaskRefine");
  });
});
