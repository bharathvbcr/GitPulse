// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  describeRemotes,
  hasSplitUrls,
  isDestructiveRemoteChange,
  nextPruneTagsStep,
  parsePruneTagsPreview,
  parseRemoteList,
  pruneTagsConsequence,
  remoteChangeConsequence,
  remoteHost,
  validateRemoteName,
  validateRemoteUrl,
  type PruneTagsPreview,
  type RemoteChange,
  type RemoteInfo,
} from "./remotes";

function remote(extra: Partial<RemoteInfo> = {}): RemoteInfo {
  return {
    name: "origin",
    fetch_url: "https://github.com/owner/repo.git",
    push_url: null,
    has_credentials: false,
    tracking_branches: 3,
    is_default: true,
    ...extra,
  };
}

describe("push URL handling", () => {
  it("treats unset push URL as non-split", () => {
    expect(hasSplitUrls(remote())).toBe(false);
  });

  it("surfaces a push URL that differs from the fetch URL", () => {
    // Either a deliberate fork workflow or work going to the wrong repo;
    // collapsing the two fields makes both invisible.
    const split = remote({ push_url: "ssh://git@github.com/me/fork.git" });
    expect(hasSplitUrls(split)).toBe(true);
  });

  it("does not call identical URLs a split", () => {
    const same = remote({ push_url: "https://github.com/owner/repo.git" });
    expect(hasSplitUrls(same)).toBe(false);
  });
});

describe("remoteHost", () => {
  it("extracts the host from every shape git accepts", () => {
    expect(remoteHost("https://github.com/o/r.git")).toBe("github.com");
    expect(remoteHost("https://alice:tok@gitlab.com/o/r.git")).toBe("gitlab.com");
    expect(remoteHost("ssh://git@ssh.dev.azure.com/v3/o/p/r")).toBe("ssh.dev.azure.com");
    expect(remoteHost("git@github.com:o/r.git")).toBe("github.com");
  });

  it("returns nothing for a local path rather than inventing a host", () => {
    expect(remoteHost("/Volumes/Disk/repo.git")).toBeNull();
    expect(remoteHost("../sibling")).toBeNull();
    expect(remoteHost(null)).toBeNull();
  });
});

describe("validation", () => {
  it("rejects names git or the shell would misread", () => {
    for (const name of ["", "  ", "-x", "a..b", "a b", "ends/", ".hidden", "x.lock", "a~1", "a^"]) {
      expect(validateRemoteName(name), `name ${JSON.stringify(name)}`).toBeTruthy();
    }
  });

  it("accepts ordinary names, including ones with dots", () => {
    for (const name of ["origin", "upstream", "my.fork", "team-a"]) {
      expect(validateRemoteName(name)).toBeNull();
    }
  });

  it("rejects URLs that would execute a helper program", () => {
    // `ext::sh -c '…'` runs an arbitrary command as a git transport.
    expect(validateRemoteUrl("ext::sh -c 'id'")).toBeTruthy();
    expect(validateRemoteUrl("transport::whatever")).toBeTruthy();
  });

  it("rejects a URL that would be read as a flag", () => {
    expect(validateRemoteUrl("--upload-pack=touch /tmp/pwn")).toBeTruthy();
  });

  it("rejects an empty URL", () => {
    expect(validateRemoteUrl("   ")).toBeTruthy();
  });

  it("accepts URLs containing spaces and hyphens", () => {
    expect(validateRemoteUrl("/Volumes/My Disk/repo.git")).toBeNull();
    expect(validateRemoteUrl("https://git.example.com/my-org/my-repo.git")).toBeNull();
  });

  it("rejects a URL carrying a control character", () => {
    expect(validateRemoteUrl("https://example.test/\u0000evil")).toBeTruthy();
    expect(validateRemoteUrl("https://example.test/a\u001bb")).toBeTruthy();
    expect(validateRemoteUrl("https://example.test/a\u007fb")).toBeTruthy();
  });

  it("accepts the transports git actually uses", () => {
    for (const url of [
      "https://github.com/o/r.git",
      "ssh://git@github.com/o/r.git",
      "git://github.com/o/r.git",
      "file:///srv/repo.git",
      "git@github.com:o/r.git",
      "/Volumes/My Disk/repo.git",
      "../sibling-repo",
    ]) {
      expect(validateRemoteUrl(url), url).toBeNull();
    }
  });
});

describe("change consequences", () => {
  const changes: RemoteChange[] = [
    { kind: "add", name: "upstream", url: "https://example.test/u.git" },
    { kind: "remove", name: "upstream" },
    { kind: "rename", name: "origin", new_name: "upstream" },
    { kind: "seturl", name: "origin", url: "https://example.test/n.git", push: false },
    { kind: "seturl", name: "origin", url: "https://example.test/n.git", push: true },
    { kind: "prune", name: "origin" },
    { kind: "clearpushurl", name: "origin" },
  ];

  it("describes every change without leaving one blank", () => {
    for (const change of changes) {
      expect(remoteChangeConsequence(change), change.kind).toBeTruthy();
    }
  });

  it("treats repointing or clearing a URL as destructive", () => {
    // It silently redirects where every future push lands — the most
    // consequential change here and the least obviously dangerous.
    expect(isDestructiveRemoteChange({ kind: "seturl", name: "o", url: "u", push: true })).toBe(true);
    expect(isDestructiveRemoteChange({ kind: "clearpushurl", name: "o" })).toBe(true);
    expect(isDestructiveRemoteChange({ kind: "remove", name: "o" })).toBe(true);
    expect(isDestructiveRemoteChange({ kind: "prune", name: "o" })).toBe(true);
    expect(isDestructiveRemoteChange({ kind: "add", name: "o", url: "u" })).toBe(false);
    expect(isDestructiveRemoteChange({ kind: "rename", name: "o", new_name: "u" })).toBe(false);
  });

  it("explains that clearing a push URL makes pushes follow the fetch URL", () => {
    const text = remoteChangeConsequence({ kind: "clearpushurl", name: "origin" });
    expect(text).toContain("origin");
    expect(text).toContain("fetch URL");
  });

  it("reassures that removing a remote keeps local work", () => {
    expect(remoteChangeConsequence({ kind: "remove", name: "origin" })).toContain(
      "local branches and commits are untouched",
    );
  });

  it("distinguishes repointing pushes from repointing fetches", () => {
    const push = remoteChangeConsequence({ kind: "seturl", name: "o", url: "u", push: true });
    const fetch = remoteChangeConsequence({ kind: "seturl", name: "o", url: "u", push: false });
    expect(push).toContain("push");
    expect(fetch).toContain("fetch");
    expect(push).not.toBe(fetch);
  });
});

describe("describeRemotes", () => {
  it("explains a local-only repository instead of showing an empty list", () => {
    // This is why a first-time user's push fails, and nothing else says so.
    expect(describeRemotes([])).toContain("only on this machine");
  });

  it("names the single remote and its host", () => {
    expect(describeRemotes([remote()])).toBe("1 remote — origin at github.com");
  });

  it("omits a host it could not determine", () => {
    expect(describeRemotes([remote({ fetch_url: "../sibling" })])).toBe("1 remote — origin");
  });

  it("counts several remotes", () => {
    expect(describeRemotes([remote(), remote({ name: "upstream" })])).toBe("2 remotes configured");
  });
});

describe("parseRemoteList", () => {
  it("unwraps a complete listing", () => {
    const parsed = parseRemoteList({ remotes: [remote()], truncated: false });
    expect(parsed.failed).toBe(false);
    expect(parsed.truncated).toBe(false);
    expect(parsed.remotes).toHaveLength(1);
    expect(parsed.remotes[0].name).toBe("origin");
  });

  it("treats a bare array as a failed read, not an empty remote list", () => {
    // A cap that hid remotes, or a probe that returned the old Vec shape,
    // must not render as "this repository exists only on this machine".
    const parsed = parseRemoteList([]);
    expect(parsed.failed).toBe(true);
    expect(parsed.remotes).toEqual([]);
    expect(parsed.truncated).toBe(false);
  });

  it("fails closed when truncated is missing", () => {
    expect(parseRemoteList({ remotes: [] }).failed).toBe(true);
    expect(parseRemoteList({ remotes: [remote()], truncated: "yes" }).failed).toBe(true);
    expect(parseRemoteList(null).failed).toBe(true);
  });

  it("carries has_credentials and fails closed when the backend omits it", () => {
    const parsed = parseRemoteList({ remotes: [remote({ has_credentials: true })], truncated: false });
    expect(parsed.remotes[0].has_credentials).toBe(true);
    const { has_credentials: _omitted, ...legacy } = remote();
    expect(parseRemoteList({ remotes: [legacy], truncated: false }).failed).toBe(true);
  });

  it("carries the truncated flag through", () => {
    const parsed = parseRemoteList({ remotes: [remote()], truncated: true });
    expect(parsed.failed).toBe(false);
    expect(parsed.truncated).toBe(true);
  });
});

describe("pruning tags", () => {
  const preview = (tags: string[], extra: Partial<PruneTagsPreview> = {}): PruneTagsPreview => ({
    remote: "origin",
    tags,
    total: tags.length,
    token: `token-${tags.join("-")}`,
    ...extra,
  });

  it("shows the tags first and fetches only after they were confirmed", async () => {
    const list = preview(["v1", "mine"]);
    const read = async () => list;
    expect(await nextPruneTagsStep("origin", null, read)).toEqual({ kind: "confirm", preview: list });
    expect(await nextPruneTagsStep("origin", list, read)).toEqual({ kind: "fetch", confirmed: list.token });
  });

  it("does not take one remote's confirmation for another", async () => {
    const other = preview(["upstream-only"], { remote: "upstream" });
    expect(await nextPruneTagsStep("upstream", preview(["v1"]), async () => other)).toEqual({
      kind: "confirm",
      preview: other,
    });
  });

  it("asks nothing when no tag would be deleted, and stops when the comparison failed", async () => {
    expect(await nextPruneTagsStep("origin", null, async () => preview([], { token: "none" }))).toEqual({
      kind: "fetch",
      confirmed: "none",
    });
    await expect(
      nextPruneTagsStep("origin", null, async () => {
        throw new Error("offline");
      }),
    ).rejects.toThrow("offline");
  });

  it("names the tags, and counts the ones it does not name", () => {
    expect(pruneTagsConsequence(preview(["v1"]))).toContain("Deletes 1 local tag that 'origin' does not have: v1.");
    const many = pruneTagsConsequence(preview(Array.from({ length: 200 }, (_, i) => `t${i}`), { total: 230 }));
    expect(many).toContain("Deletes 230 local tags");
    expect(many).toContain("t9 and 220 more");
    expect(many).not.toContain("t10,");
  });

  it("never reads a broken answer as nothing to delete", () => {
    const good = preview(["v1"]);
    expect(parsePruneTagsPreview(good)).toEqual(good);
    for (const bad of [null, [], {}, { ...good, token: "" }, { ...good, total: 0 }, { ...good, tags: [] }, { ...good, tags: [1] }]) {
      expect(() => parsePruneTagsPreview(bad), JSON.stringify(bad)).toThrow("not readable");
    }
  });
});
