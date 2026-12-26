// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import CloneModal from "./CloneModal.svelte";

const source = readFileSync(new URL("./CloneModal.svelte", import.meta.url), "utf8");
const between = (from: string, to: string) => {
  const start = source.indexOf(from);
  const end = source.indexOf(to, start);
  expect(start, from).toBeGreaterThan(-1);
  expect(end, to).toBeGreaterThan(start);
  return source.slice(start, end);
};

it("compiles without warnings", () => {
  const { warnings } = compile(source, { generate: "client", filename: "CloneModal.svelte" });
  expect(warnings).toEqual([]);
});

// A running clone needs a backend and a DOM, which a server render has not, so
// what the buttons do while one runs is read from the source.
describe("CloneModal cancel", () => {
  it("offers a plain Cancel while nothing is running", () => {
    const { body } = render(CloneModal, { props: { isOpen: true } });
    expect(body).toMatch(/<button class="gp-btn">Cancel<\/button>/);
    expect(body).not.toContain("Cancel clone");
  });

  it("stops the running clone instead of disabling Cancel", () => {
    expect(source).toMatch(/\{#if isCloning\}\s*<button onclick=\{cancelClone\} disabled=\{!runningCloneId \|\| isCancelling\}/);
    const cancel = between("async function cancelClone()", "function requestClose()");
    expect(cancel).toContain('invoke<boolean>("cmd_cancel_clone", { progressId: id })');
    expect(cancel).toContain("if (!found && runningCloneId === id) isCancelling = false;");
  });

  it("cancels the clone it started, by the same id", () => {
    const clone = between("async function handleClone()", "async function cancelClone()");
    expect(clone).toMatch(/runningCloneId = progressId;\s*const clonedPath = await invoke<string>\("cmd_clone_repo"/);
    expect(clone).toMatch(/finally \{[\s\S]*runningCloneId = null;\s*isCancelling = false;/);
  });

  it("says a cancelled clone was cancelled, not that it failed", () => {
    const clone = between("async function handleClone()", "async function cancelClone()");
    expect(clone).toContain('if (ipcErrorKind(err) === "remote_cancelled") cancelNote = "Clone cancelled.";');
    expect(source).toMatch(/\{#if cancelNote\}\s*<p role="status"/);
  });

  it("does not open a clone that finished after Cancel, and says where it is", () => {
    const clone = between("async function handleClone()", "async function cancelClone()");
    const finished = clone.indexOf("if (cancelAsked) {");
    expect(finished).toBeGreaterThan(-1);
    expect(finished).toBeLessThan(clone.indexOf("repoStore.openRepo(clonedPath"));
    expect(clone).toMatch(/if \(cancelAsked\) \{[\s\S]*?\$\{clonedPath\}[\s\S]*?return;/);
  });
});

describe("CloneModal destination", () => {
  it("fills only an empty destination, and previews where the clone lands", () => {
    expect(source).toContain("if (!closed && !untrack(() => targetDir).trim()) targetDir = dir;");
    expect(source).toContain("Clones into <span");
    expect(source).toContain("{destination.problem}</p>");
  });

  it("checks the destination again before it downloads anything", () => {
    const clone = between("async function handleClone()", "async function cancelClone()");
    const check = clone.indexOf('"cmd_preview_clone_destination"');
    const refused = clone.indexOf("if (destination?.problem) {");
    expect(check).toBeGreaterThan(-1);
    expect(refused).toBeGreaterThan(check);
    // A check that failed leaves no older preview behind to refuse the clone.
    expect(clone.slice(check, refused)).toMatch(/catch \{[^}]*destination = null;/);
    expect(clone.indexOf('"cmd_clone_repo"')).toBeGreaterThan(refused);
  });
});

describe("CloneModal trust", () => {
  it("offers trust unticked, and forgets the answer after each clone", () => {
    const { body } = render(CloneModal, { props: { isOpen: true } });
    expect(body).toContain("Trust this repository after cloning");
    expect(body).not.toMatch(/<input[^>]*\schecked/);
    expect(source).toContain("let trustAfterClone = $state(false);");
    expect(source).toMatch(/if \(trustAfterClone\) \{[^}]*trustAfterClone = false;/);
  });

  it("still opens a clone whose trust was declined, without asking twice", () => {
    const clone = between("async function handleClone()", "async function cancelClone()");
    expect(clone).toMatch(/catch \(err: unknown\) \{[^}]*deferTrust = true;/);
    expect(clone).toContain("repoStore.openRepo(clonedPath, { deferTrust })");
  });
});
