// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import type { ForcePushBranch } from "../branches/forcePush";
import SidebarPushMenu from "./SidebarPushMenu.svelte";

const source = readFileSync(new URL("./SidebarPushMenu.svelte", import.meta.url), "utf8");
const branches = readFileSync(new URL("./BranchList.svelte", import.meta.url), "utf8");

const branch = (patch: Partial<ForcePushBranch> = {}): ForcePushBranch => ({
  name: "feat/a",
  is_remote: false,
  is_default: false,
  is_gone: false,
  upstream: "origin/feat/a",
  behind_count: 1,
  ...patch,
});

/** The opening tag and text of the menu row that reads `label`. */
function row(value: ForcePushBranch | null, label: string): string {
  const { body } = render(SidebarPushMenu, { props: { anchor: null, branch: value, onClose: () => {} } });
  const found = body.match(/<button[\s\S]*?<\/button>/g)?.find((html) => html.includes(`${label}</span>`));
  expect(found, label).toBeDefined();
  return found!;
}

describe("SidebarPushMenu", () => {
  it("compiles without warnings", () => {
    expect(compile(source, { generate: "client", filename: "SidebarPushMenu.svelte" }).warnings).toEqual([]);
  });

  it("offers each pull by what it does", () => {
    for (const [label, call] of [
      ["Pull (fast-forward only)", "pull(undefined, { ffOnly: true })"],
      ["Pull (rebase)", "pull(true)"],
      ["Pull (autostash)", "pull(undefined, { autostash: true })"],
    ]) {
      row(branch(), label);
      expect(source.slice(0, source.indexOf(`<span>${label}</span>`)).lastIndexOf(call)).toBeGreaterThan(
        source.slice(0, source.indexOf(`<span>${label}</span>`)).lastIndexOf("<button"),
      );
    }
  });

  it("offers a push to each remote only when there is more than one, and names the branch with it", () => {
    expect(source).toContain("list.remotes.length > 1");
    expect(source).toContain("{#each remotes as remote (remote)}");
    expect(source).toContain("await repoStore.push(remote, name)");
    // A list that could not be read is said, not shown as "one remote".
    expect(source).toContain("Couldn't list the remotes.");
  });

  it("offers the force push for a diverged branch and says what it replaces", () => {
    const html = row(branch(), "Force push…");
    expect(html).not.toMatch(/\sdisabled(=|\s|>)/);
    expect(html).toContain("Replace origin/feat/a with your local branch");
  });

  it("keeps it off, with the reason, on a protected branch", () => {
    const html = row(branch({ name: "main", upstream: "origin/main", is_default: true }), "Force push…");
    expect(html).toMatch(/\sdisabled(=|\s|>)/);
    expect(html).toContain("protected branch");
  });

  it("reaches a forced push only through the confirmation, here and in the branch menu", () => {
    for (const text of [source, branches]) {
      expect(text).toContain("await confirmForcePush(");
      expect(text).not.toMatch(/repoStore\.push\([^)]*true/);
    }
    expect(branches).toContain("{#if planForcePush(b).ok}");
  });
});
