import { readFileSync } from "node:fs";
import { get } from "svelte/store";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import DeliveryTransactionBar from "../components/DeliveryTransactionBar.svelte";
import {
  formatAdapterLabel,
  pendingProposalRef,
  requestOpenProposal,
  type DeliveryTransaction,
} from "./delivery";

function makeTransaction(overrides: Partial<DeliveryTransaction> = {}): DeliveryTransaction {
  return {
    id: "tx-1",
    adapter_kind: "github_cli",
    adapter_label: "GitHub CLI Adapter",
    remote: "origin",
    target_branch: "main",
    status: "paused_for_conflict",
    current_step: 4,
    steps: [
      { step_number: 1, key: "restack", label: "Local Restack", status: "completed", detail: "2 branches" },
      { step_number: 2, key: "push", label: "Force-with-lease Push", status: "completed", detail: "2 pushed" },
      { step_number: 3, key: "retarget", label: "Retarget PR Bases", status: "completed", detail: "PR #12 -> feat/auth" },
      { step_number: 4, key: "verify", label: "Scratch Verify Proposal", status: "paused", detail: "1 pending proposal" },
      { step_number: 5, key: "land", label: "CAS Land to main", status: "pending", detail: null },
    ],
    branches: [],
    proposals: [],
    verdict_cache: { verdicts: [], verified_trees: ["a".repeat(40)] },
    updated_at: 1700000000,
    last_error: null,
    refs_synced: true,
    ...overrides,
  };
}

describe("forge/delivery", () => {
  it("formats adapter labels cleanly for both GitHub CLI and plain Git remotes", () => {
    expect(formatAdapterLabel("github_cli")).toBe("GitHub CLI Adapter");
    expect(formatAdapterLabel("git_push_only")).toBe("Git Push-Only Adapter");
  });

  it("publishes pending proposal refs for WorktreesPanel -> ConflictEditor handoff", () => {
    pendingProposalRef.set(null);
    requestOpenProposal("refs/gitpulse/proposals/lane-1");
    expect(get(pendingProposalRef)).toBe("refs/gitpulse/proposals/lane-1");
    pendingProposalRef.set(null);
  });

  it("renders DeliveryTransactionBar with 5 steps, adapter badge, and resume button", () => {
    const tx = makeTransaction();
    const { body } = render(DeliveryTransactionBar, {
      props: {
        transaction: tx,
        onResume: () => {},
        onRefresh: () => {},
      },
    });
    expect(body).toContain("Local Delivery Transaction");
    expect(body).toContain("GitHub CLI Adapter");
    expect(body).toContain("Paused · Step 4");
    expect(body).toContain("Local Restack");
    expect(body).toContain("Force-with-lease Push");
    expect(body).toContain("Retarget PR Bases");
    expect(body).toContain("Scratch Verify Proposal");
    expect(body).toContain("CAS Land to main");
    expect(body).toContain("Resume transaction");
    expect(body).toContain("1 verified tree");
  });

  it("renders Git Push-Only Adapter state when gh CLI is absent", () => {
    const tx = makeTransaction({
      adapter_kind: "git_push_only",
      adapter_label: "Git Push-Only Adapter",
      status: "completed",
      steps: [
        { step_number: 1, key: "restack", label: "Local Restack", status: "completed", detail: null },
        { step_number: 2, key: "push", label: "Force-with-lease Push", status: "completed", detail: null },
        { step_number: 3, key: "retarget", label: "Retarget PR Bases", status: "completed", detail: "skipped (push-only)" },
        { step_number: 4, key: "verify", label: "Scratch Verify Proposal", status: "completed", detail: null },
        { step_number: 5, key: "land", label: "CAS Land to main", status: "completed", detail: null },
      ],
    });
    const { body } = render(DeliveryTransactionBar, { props: { transaction: tx } });
    expect(body).toContain("Git Push-Only Adapter");
    expect(body).toContain("Verified &amp; Landed");
  });

  it("wires policy-gated PR base retargeting, proposal jumps, and scratch verify + CAS land across views", () => {
    const stackSrc = readFileSync(new URL("../components/CodeStackViewer.svelte", import.meta.url), "utf8");
    const worktreesSrc = readFileSync(new URL("../components/WorktreesPanel.svelte", import.meta.url), "utf8");
    const conflictSrc = readFileSync(new URL("../components/ConflictEditor.svelte", import.meta.url), "utf8");

    expect(stackSrc).toContain('kind: "update_base"');
    expect(stackSrc).toContain("DeliveryTransactionBar");
    expect(worktreesSrc).toContain("out.proposal_ref");
    expect(worktreesSrc).toContain("out.would_refuse");
    expect(worktreesSrc).toContain("out.green_ref_note");
    expect(worktreesSrc).toContain("Inspect proposal");
    expect(conflictSrc).toContain("verifyConflictProposal");
    expect(conflictSrc).toContain("landConflictProposal");
    expect(conflictSrc).toContain("dropConflictProposal");
    expect(conflictSrc).toContain("Verify & Land Proposal");
  });
});
