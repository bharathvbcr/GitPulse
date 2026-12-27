// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import GitHubRemotePicker from "./GitHubRemotePicker.svelte";
import type { GitHubRemoteOption } from "../../github/types";

const option = (name: string, owner: string, selected: boolean): GitHubRemoteOption => ({
  name,
  host: "github.com",
  owner,
  repo: "app",
  selected,
});

const html = (remotes: GitHubRemoteOption[]) =>
  render(GitHubRemotePicker, { props: { remotes, onChoose: () => {} } }).body;

describe("GitHubRemotePicker", () => {
  it("names each remote with its repository and marks the one in use", () => {
    const body = html([option("origin", "me", false), option("upstream", "acme", true)]);
    expect(body).toContain("origin: me/app");
    expect(body).toMatch(/<option value="upstream" selected[^>]*>upstream: acme\/app/);
    expect(body).not.toMatch(/<option value="origin" selected/);
  });

  it("shows nothing when there is nothing to choose", () => {
    expect(html([])).not.toContain("<select");
    expect(html([option("origin", "me", true)])).not.toContain("<select");
  });
});

describe("GitHubPanel remote choice", () => {
  const panel = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "..", "GitHubPanel.svelte"),
    "utf8",
  );
  const start = panel.indexOf("async function chooseRemote(");
  const body = panel.slice(start, panel.indexOf("\n  }\n", start));

  it("drops the other repository's listings before it reads the chosen one", () => {
    expect(start).toBeGreaterThan(-1);
    const dropped = body.indexOf("dropRemoteRows();");
    const drop = panel.indexOf("function dropRemoteRows(");
    expect(panel.slice(drop, panel.indexOf("\n  }\n", drop))).toContain("ctx = null;");
    expect(body).toContain("invalidateGitHubContext(repo)");
    expect(dropped).toBeGreaterThan(body.indexOf('"cmd_github_set_default_remote"'));
    expect(dropped).toBeLessThan(body.indexOf("reloadThenNotice("));
  });

  it("ignores a background read or run poll that began before the choice", () => {
    expect(body.indexOf("remoteEpoch += 1")).toBeLessThan(body.indexOf("dropRemoteRows();"));
    expect(body).toContain("remoteEpoch += 1");
    for (const [name, applied] of [
      ["pollRunsOnce", "liveRuns = report"],
      ["refreshQuietly", "ctx = next"],
    ]) {
      const at = panel.indexOf(`async function ${name}(`);
      const read = panel.slice(at, panel.indexOf(applied, at));
      expect(read).toContain("const epoch = remoteEpoch;");
      expect(read).toContain("epoch !== remoteEpoch) return");
    }
  });
});
