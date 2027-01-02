// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import WelcomeRepositoryScan from "./WelcomeRepositoryScan.svelte";

const read = (rel: string) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), "utf8");
const source = read("./WelcomeRepositoryScan.svelte");

describe("WelcomeRepositoryScan", () => {
  it("offers the two searches and shows no result before one is asked for", () => {
    const { body } = render(WelcomeRepositoryScan);
    expect(body).toContain("Find repositories");
    expect(body).toContain("Search a folder…");
    expect(body).not.toContain('role="status"');
  });

  it("searches only from a click", () => {
    expect(source).not.toMatch(/onMount|\$effect/);
    expect(source.match(/void search\(/g)).toHaveLength(2);
    expect(source.match(/onclick=\{\(\) => void search\((true|false)\)\}/g)).toHaveLength(2);
  });

  it("opens a found repository the usual way and grants no trust", () => {
    expect(source).toContain("onclick={() => repoStore.openRepo(repo.path)}");
    expect(source).not.toMatch(/cmd_grant|requestRepositoryTrust|cmd_trust/);
  });

  it("is on the welcome screen", () => {
    expect(read("../../App.svelte")).toContain("<WelcomeRepositoryScan />");
  });
});
