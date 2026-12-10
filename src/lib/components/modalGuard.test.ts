import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { guardedDismiss } from "./modalGuard";

describe("guardedDismiss", () => {
  it("closes when the modal is idle", () => {
    const onClose = vi.fn();
    guardedDismiss(false, onClose);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("is a no-op while the operation runs — dismiss cannot bypass a disabled Cancel", () => {
    const onClose = vi.fn();
    guardedDismiss(true, onClose);
    expect(onClose).not.toHaveBeenCalled();
  });

  it("tolerates a missing onClose either way", () => {
    expect(() => guardedDismiss(false)).not.toThrow();
    expect(() => guardedDismiss(true)).not.toThrow();
  });
});

describe("every modal with an in-flight operation uses this owner", () => {
  it("is the single implementation of the rule, not a third copy", () => {
    // The helper documented the rule and had no callers; both modals carried
    // their own inline copy of it. A rule with two implementations is a rule
    // that will drift.
    const read = (name: string) =>
      readFileSync(new URL(`./${name}.svelte`, import.meta.url), "utf8");
    for (const [name, busy] of [
      ["CloneModal", "isCloning"],
      ["RebaseModal", "isExecuting"],
    ] as const) {
      const source = read(name);
      expect(source).toContain("guardedDismiss");
      expect(source).toContain(`guardedDismiss(${busy}, onClose)`);
      // The inline shape this replaced.
      expect(source).not.toContain(`if (${busy}) return;\n    onClose?.();`);
    }
  });
});

describe("locked modal forms and cooperative cancellation", () => {
  const readModal = (name: string) =>
    readFileSync(new URL(`./${name}.svelte`, import.meta.url), "utf8");

  it("CloneModal locks all editable inputs inside a disabled fieldset and offers Stop clone", () => {
    const source = readModal("CloneModal");
    const fieldsetStart = source.indexOf("<fieldset disabled={isCloning}");
    const fieldsetEnd = source.indexOf("</fieldset>", fieldsetStart);
    expect(fieldsetStart).toBeGreaterThan(-1);
    expect(fieldsetEnd).toBeGreaterThan(fieldsetStart);

    const lockedRegion = source.slice(fieldsetStart, fieldsetEnd);
    for (const control of [
      'id="clone-url"',
      'id="clone-dest"',
      "onclick={pickTargetDir}",
      'id="clone-branch"',
      'id="clone-depth"',
      "<Checkbox",
    ]) {
      expect(lockedRegion).toContain(control);
    }

    // Stop button lives outside the disabled fieldset so it remains interactive.
    const footerRegion = source.slice(fieldsetEnd);
    expect(footerRegion).toContain("onclick={stopClone}");
    expect(footerRegion).toContain("Stop clone");
    expect(footerRegion).toContain("Stopping…");
    expect(source).toContain('"cmd_cancel_clone"');
    expect(source).toContain('ipcErrorKind(err) === "operation_cancelled"');
  });

  it("RebaseModal locks target branch and commit rows, guards Alt+Arrow shortcuts, and offers Stop rebase", () => {
    const source = readModal("RebaseModal");
    // The Dialog puts the target branch in its headerActions snippet and the
    // commit rows in the body, so each region carries its own disabled fieldset.
    const lockedRegions: string[] = [];
    let fieldsetEnd = -1;
    for (
      let fieldsetStart = source.indexOf("<fieldset disabled={isExecuting}");
      fieldsetStart !== -1;
      fieldsetStart = source.indexOf("<fieldset disabled={isExecuting}", fieldsetEnd)
    ) {
      fieldsetEnd = source.indexOf("</fieldset>", fieldsetStart);
      expect(fieldsetEnd).toBeGreaterThan(fieldsetStart);
      lockedRegions.push(source.slice(fieldsetStart, fieldsetEnd));
    }
    expect(lockedRegions.length).toBeGreaterThan(0);

    const lockedRegion = lockedRegions.join("\n");
    for (const control of [
      'id="rebase-onto"',
      "bind:value={commit.action}",
      "bind:value={commit.summary}",
      "onclick={() => reorderCommit(idx, -1)}",
      "onclick={() => reorderCommit(idx, 1)}",
    ]) {
      expect(lockedRegion).toContain(control);
    }

    // Keyboard reorder shortcut must be ignored while isExecuting is true.
    expect(lockedRegion).toMatch(/onkeydown=\{\(e\)\s*=>\s*\{\s*if \(isExecuting\) return;/);

    // Stop button lives outside the disabled fieldset so it remains interactive.
    const footerRegion = source.slice(fieldsetEnd);
    expect(footerRegion).toContain("onclick={stopRebase}");
    expect(footerRegion).toContain("Stop rebase");
    expect(footerRegion).toContain("Stopping…");
    expect(source).toContain("repoStore.cancelRebase(");
    expect(source).toContain('ipcErrorKind(result.cause) === "operation_cancelled"');
    expect(source).toContain("repoStore.refresh(repoPath)");
  });
});
