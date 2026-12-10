import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const read = (rel: string) => readFileSync(new URL(rel, import.meta.url), "utf8");

describe("PushRecoveryModal and force-with-lease UI entry points", () => {
  const modalSource = read("./PushRecoveryModal.svelte");

  it("builds on Dialog.svelte and never parses raw Git stderr text", () => {
    expect(modalSource).toContain('import Dialog from "./Dialog.svelte"');
    expect(modalSource).toContain("<Dialog");
    expect(modalSource).toContain('ipcErrorKind(outcome.cause)');
    expect(modalSource).not.toContain("non-fast-forward");
    expect(modalSource).not.toContain("stale info");
    expect(modalSource).not.toContain("fetch first");
    expect(modalSource).not.toContain("remote ref updated since checkout");
  });

  it("offers Pull (rebase) as primary and Force push with lease as destructive on rejected pushes", () => {
    expect(modalSource).toContain("Pull (rebase)");
    expect(modalSource).toContain("Force push with lease");
    expect(modalSource).toContain("repoStore.pull(");
    expect(modalSource).toContain("repoStore.push(");
    expect(modalSource).toContain("current.target");
  });

  it("gates default/protected branches with an explicit acknowledgment checkbox", () => {
    expect(modalSource).toContain("requiresAck");
    expect(modalSource).toContain("<Checkbox");
    expect(modalSource).toContain("push-recovery-protected-warning");
    expect(modalSource).toContain("(requiresAck && !acknowledged)");
  });

  it("offers Fetch and review instead of force-push when staleLease is true", () => {
    expect(modalSource).toContain("push-recovery-stale-lease");
    expect(modalSource).toContain("Fetch and review");
    expect(modalSource).toContain("repoStore.fetch(");
    expect(modalSource).toContain("{#if request.staleLease}");
  });

  it("surfaces policy denials without offering an override loop", () => {
    expect(modalSource).toContain("recordPushRecoveryRefusal");
    expect(modalSource).toContain("push-recovery-refusal");
    expect(modalSource).toContain("{#if !request.forceBlocked}");
  });

  it("exposes confirmed Force push with lease… across BranchList, Command Palette, and CodeStackViewer", () => {
    const branchList = read("./BranchList.svelte");
    const catalog = read("../palette/catalog.ts");
    const stackViewer = read("./CodeStackViewer.svelte");

    expect(branchList).toContain("Force push with lease…");
    expect(branchList).toContain("openForcePushConfirm(");

    expect(catalog).toContain('id: "push-force-with-lease"');
    expect(catalog).toContain("Force push with lease…");
    expect(catalog).toContain("openForcePushConfirm(");

    expect(stackViewer).toContain("Force push with lease…");
    expect(stackViewer).toContain("openForcePushConfirm(");
    expect(stackViewer).toContain("repoStore.push(undefined, item.branch, forcePush, target)");
  });
});
