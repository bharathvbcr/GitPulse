import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import AgentDecisions from "./AgentDecisions.svelte";
import type { TaskRun } from "../workbench/client";

const source = readFileSync(new URL("./AgentDecisions.svelte", import.meta.url), "utf8");

const sampleRun: TaskRun = {
  id: "run-1",
  revision: 1,
  updated_at: 1000,
  task_id: "task-1",
  source_revision: 2,
  repository_id: "repo-1",
  repository_revision: 3,
  owner_id: "host",
  session_id: "session-1",
  provider: "codex",
  provider_thread_id: "thread-1",
  permission_mode: "ask",
  policy_revision: 1,
  cwd: "/repo",
  branch: "main",
  state: "running",
  created_at: 1000,
  started_at: 1000,
  ended_at: null,
  exit_code: null,
  summary: "",
  error: "",
} as unknown as TaskRun;

describe("AgentDecisions", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "AgentDecisions.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("renders through ApprovalRequestCard with formatted payloads, plain-language status labels, and collapsed Request details", () => {
    expect(source).toContain("import ApprovalRequestCard from \"./ApprovalRequestCard.svelte\";");
    expect(source).toContain("import { formatDecisionPayload } from \"../workbench/formatDecisionPayload\";");
    expect(source).toContain("<ApprovalRequestCard");
    expect(source).toContain('pending: "Needs review"');
    expect(source).toContain('decided: "Saved"');
    expect(source).toContain('dispatching: "Sending"');
    expect(source).toContain('resolved: "Confirmed"');
    expect(source).toContain('cancelled: "Canceled"');
    expect(source).not.toContain("Decision saved · delivery pending");
    expect(source).not.toContain("Delivery attempted · awaiting provider confirmation");
    expect(source).not.toContain("Provider confirmed resolution");
    expect(source).toContain("{#snippet details()}");
    expect(source).toContain("Repository {item.repository_id}");
    expect(source).toContain("formatted.raw");
    expect(source).toContain("decisionWrite(source, choice, answer)");
  });

  it("renders initial empty shell cleanly on SSR", () => {
    const { body } = render(AgentDecisions, {
      props: { run: sampleRun, active: false },
    });
    expect(body).toContain('aria-label="Agent requests"');
    expect(body).toContain("Refresh requests");
  });
});
