import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { compile } from "svelte/compiler";
import type { TaskRevision } from "../workbench/client";
import type { GreenRefEntry, LandIdentityRecord } from "./types";
import {
  classifyLandingRecord,
  closeProvenanceInspector,
  describeGreenRefDistance,
  diffTaskRevisions,
  formatRelativeTime,
  listGreenRefs,
  listLandIdentities,
  openProvenanceInspector,
  provenanceInspectorStore,
} from "./inspector";

const drawerSource = readFileSync(
  new URL("../components/ProvenanceInspectorDrawer.svelte", import.meta.url),
  "utf8",
);

function makeRevision(overrides: Partial<TaskRevision> = {}): TaskRevision {
  return {
    id: "task-42",
    revision: 1,
    updated_at: 1_700_000_000,
    title: "Initial title",
    kind: "task",
    status: "backlog",
    priority: 2,
    severity: null,
    owner: null,
    due_at: null,
    labels: [],
    repository_ids: ["repo-1"],
    primary_repository_id: "repo-1",
    home_workspace_id: null,
    position: 1,
    archived: false,
    completed_at: null,
    description: "",
    acceptance_criteria: [],
    checklist: [],
    links: [],
    ...overrides,
  };
}

describe("provenance inspector client, store, and helpers", () => {
  it("invokes cmd_list_land_identities and cmd_list_green_refs with normalized arguments", async () => {
    const mockInvoke = vi.fn().mockResolvedValue([]);

    await listLandIdentities("/repo/path", { targetRef: "main", includeAborted: false, limit: 25 }, mockInvoke);
    expect(mockInvoke).toHaveBeenCalledWith("cmd_list_land_identities", {
      repoPath: "/repo/path",
      targetRef: "main",
      includeAborted: false,
      limit: 25,
    });

    await listGreenRefs("/repo/path", { branch: "release/0.2" }, mockInvoke);
    expect(mockInvoke).toHaveBeenCalledWith("cmd_list_green_refs", {
      repoPath: "/repo/path",
      branch: "release/0.2",
    });
  });

  it("manages drawer open state, tab switching, and entity scoping", () => {
    provenanceInspectorStore.reset();
    expect(get(provenanceInspectorStore).open).toBe(false);

    openProvenanceInspector({ taskId: "task-9", taskTitle: "Fix merge" });
    expect(get(provenanceInspectorStore)).toMatchObject({
      open: true,
      tab: "revisions",
      taskId: "task-9",
      taskTitle: "Fix merge",
    });

    provenanceInspectorStore.setTab("events");
    expect(get(provenanceInspectorStore).tab).toBe("events");

    openProvenanceInspector({ tab: "landings", branch: "main" });
    expect(get(provenanceInspectorStore)).toMatchObject({
      open: true,
      tab: "landings",
      branch: "main",
    });

    provenanceInspectorStore.setTab("green-refs");
    expect(get(provenanceInspectorStore)).toMatchObject({
      open: true,
      tab: "green-refs",
      branch: "main",
    });

    closeProvenanceInspector();
    expect(get(provenanceInspectorStore).open).toBe(false);
  });

  it("computes field-level diffs across task revisions", () => {
    const r1 = makeRevision({ revision: 1, title: "Draft", status: "backlog", labels: ["v1"] });
    const r2 = makeRevision({
      revision: 2,
      title: "Final",
      status: "done",
      labels: ["v1", "shipped"],
      owner: "alice",
    });

    const diffs = diffTaskRevisions(r2, r1);
    expect(diffs).toEqual([
      { field: "Title", before: "Draft", after: "Final" },
      { field: "Status", before: "backlog", after: "done" },
      { field: "Owner", before: "(empty)", after: "alice" },
      { field: "Labels", before: "v1", after: "v1, shipped" },
    ]);

    const initial = diffTaskRevisions(r1, null);
    expect(initial.some((d) => d.field === "Title" && d.before === "(initial)" && d.after === "Draft")).toBe(true);
  });

  it("classifies landing records including reverted_by badges", () => {
    const base: LandIdentityRecord = {
      id: 1,
      target_ref: "refs/heads/main",
      source_oid: "a14b2c0000000000000000000000000000000000",
      landed_oid: "9f2c4a1000000000000000000000000000000000",
      status: "confirmed",
      invocation_id: null,
      recorded_at: "2026-12-11T10:00:00Z",
      reachable: true,
      reverted_by: null,
    };

    expect(classifyLandingRecord(base)).toEqual({ label: "Confirmed", tone: "ok" });
    expect(
      classifyLandingRecord({
        ...base,
        reverted_by: "d81e30f999999999999999999999999999999999",
      }),
    ).toEqual({ label: "Reverted by d81e30f", tone: "danger", mono: true });
    expect(classifyLandingRecord({ ...base, reachable: false })).toEqual({
      label: "Already landed",
      tone: "neutral",
    });
  });

  it("describes green ref tip distance states", () => {
    const base: GreenRefEntry = {
      branch: "main",
      green_ref: "refs/gitpulse/green/main",
      green_oid: "a14b2c0000000000000000000000000000000000",
      green_committed_at: 1_700_000_000,
      branch_tip_oid: "a14b2c0000000000000000000000000000000000",
      tip_distance: 0,
      behind_green: 0,
    };

    expect(describeGreenRefDistance(base)).toEqual({ label: "At green watermark", tone: "ok" });
    expect(describeGreenRefDistance({ ...base, tip_distance: 1 })).toEqual({
      label: "1 commit ahead of green",
      tone: "warn",
    });
    expect(describeGreenRefDistance({ ...base, tip_distance: 4 })).toEqual({
      label: "4 commits ahead of green",
      tone: "warn",
    });
    expect(describeGreenRefDistance({ ...base, tip_distance: 2, behind_green: 1 })).toEqual({
      label: "Diverged (+2 / -1)",
      tone: "danger",
    });
    expect(describeGreenRefDistance({ ...base, branch_tip_oid: null, tip_distance: null, behind_green: null })).toEqual({
      label: "Local branch missing",
      tone: "neutral",
    });
  });

  it("formats relative timestamps cleanly", () => {
    const now = Date.parse("2026-12-11T12:00:00Z");
    expect(formatRelativeTime("2026-12-11T11:46:00Z", now)).toBe("14m ago");
    expect(formatRelativeTime("2026-12-11T10:00:00Z", now)).toBe("2h ago");
    expect(formatRelativeTime("2026-12-10T10:00:00Z", now)).toBe("Yesterday");
    expect(formatRelativeTime(null, now)).toBe("—");
  });

  it("compiles ProvenanceInspectorDrawer.svelte with zero warnings and exposes all four tabs", () => {
    const { warnings } = compile(drawerSource, {
      generate: "client",
      filename: "ProvenanceInspectorDrawer.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(drawerSource).toContain("Task revisions");
    expect(drawerSource).toContain("Board events");
    expect(drawerSource).toContain("Landings");
    expect(drawerSource).toContain("Green refs");
    expect(drawerSource).toContain("Read-only audit view");
    expect(drawerSource).toContain("Load more");
  });
});
