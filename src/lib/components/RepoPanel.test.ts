// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RepoPanel from "./RepoPanel.svelte";
import { MAX_FETCH_DEEPEN, parseFetchDeepen, parseRemoteList } from "../repos/remotes";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "RepoPanel.svelte"), "utf8");

describe("RepoPanel remotes", () => {
  it("renders the remotes heading", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Remotes");
  });

  it("invokes add, set-url, rename, prune and remove through the store", () => {
    expect(source).toContain('kind: "add"');
    expect(source).toContain('kind: "seturl"');
    expect(source).toContain('kind: "rename"');
    expect(source).toContain('kind: "prune"');
    expect(source).toContain('kind: "remove"');
    expect(source).toContain("repoStore.remoteChange");
    expect(source).toContain("isDestructiveRemoteChange");
    expect(source).toContain("remoteChangeConsequence");
    expect(source).toContain("submitRename");
  });

  it("says when the remote list was capped instead of looking complete", () => {
    expect(source).toContain("remotesTruncated");
    expect(source).toContain("More exist in .git/config and are not listed.");
  });

  it("prefills Set URL from the backend's display URL, never a token", () => {
    // The backend owns redaction and re-attaches stored credentials when the
    // display form is submitted unchanged, so the prefill is the display URL
    // and the panel carries no second redactor of its own.
    expect(source).toContain('editUrl = remote.fetch_url ?? "";');
    expect(source).not.toContain("redactRemoteUrl");
    expect(source).not.toContain("carriesEmbeddedCredential");
    expect(source).toContain("{#if remote.has_credentials}");
    // The only value the list handler can prefill from is the parsed payload.
    const parsed = parseRemoteList({
      remotes: [
        { name: "origin", fetch_url: "https://user@host/o/r.git", push_url: null, has_credentials: true, tracking_branches: 0, is_default: true },
      ],
      truncated: false,
    });
    expect(parsed.remotes[0].fetch_url).not.toMatch(/:[^@/]+@/);
  });

  it("offers an explicit way to remove saved credentials from Set URL", () => {
    expect(source).toContain("drop_credentials: editDropCredentials");
    expect(source).toContain("checked={editDropCredentials}");
    expect(source).toMatch(/\{#if remote\.has_credentials\}\s*<div class="w-full">\s*<Checkbox/);
  });

  it("arms destructive remote changes before executing them", () => {
    expect(source).toContain("Confirm prune");
    expect(source).toContain("Confirm remove");
    expect(source).toContain("Confirm URL");
    expect(source).toContain("Confirm clear push URL");
  });

  it("supports independent Fetch/Push URL editing and clearing custom push URLs", () => {
    expect(source).toContain('kind: "clearpushurl"');
    expect(source).toContain("push: editPush");
    expect(source).not.toMatch(/kind:\s*"seturl"[\s\S]{0,80}push:\s*false/);
    expect(source).toContain("Fetch URL");
    expect(source).toContain("Push URL");
    expect(source).toContain('editUrl = remote.push_url ?? remote.fetch_url ?? "";');
    expect(source).toContain("`remote-seturl-${change.push ? \"push\" : \"fetch\"}-${change.name}`");
    expect(source).toContain("Clear push URL");
  });
});

describe("RepoPanel section headers on a failed read", () => {
  // The headers sit above the body's own error line; a failed read leaves the
  // list empty and `*Loaded` true, so without an error arm the header would
  // state "No remotes configured" / "has no submodules" as fact.
  const header = (name: string) => {
    const at = source.indexOf(`{${name}Error ? "Couldn't read ${name}"`);
    expect(at, `${name} header has no error arm`).toBeGreaterThan(-1);
    return source.slice(source.lastIndexOf("<span", at), source.indexOf("</span>", at));
  };

  it("names the failure instead of describing an empty list", () => {
    expect(header("remotes")).toContain("remotesLoaded ? describeRemotes(remotes) : null");
    expect(header("remotes")).toContain("<Skeleton");
    expect(header("submodules")).toContain("submodulesLoaded ? describeSubmodules(submodules) : null");
    expect(header("submodules")).toContain("<Skeleton");
  });

  it("checks the error before the loaded flag and uses the body's error colour", () => {
    for (const name of ["remotes", "submodules"]) {
      const h = header(name);
      expect(h.indexOf(`${name}Error ?`)).toBeLessThan(h.indexOf(`${name}Loaded ?`));
      expect(h).toContain("text-danger");
    }
  });

  it("keeps the header reload, which reloads both lists, as the retry", () => {
    expect(source).toContain("onclick={() => void load()}");
    const load = source.slice(source.indexOf("await Promise.all(["));
    expect(load.slice(0, load.indexOf("]);"))).toContain("repoStore.listSubmodules()");
    expect(load.slice(0, load.indexOf("]);"))).toContain("repoStore.listRemotes()");
  });
});

describe("RepoPanel submodules", () => {
  it("exposes sync and deinit, not only initialize", () => {
    expect(source).toContain('kind: "sync"');
    expect(source).toContain('kind: "deinit"');
    expect(source).toContain("activateSubmodule");
    expect(source).toContain("canDeinit");
    expect(source).toContain("canSync");
  });

  it("says when the submodule list was capped instead of looking complete", () => {
    expect(source).toContain("submodulesTruncated");
    expect(source).toContain("More exist and are not listed.");
  });

  it("never force-deinits; an unknown dirty tree is not discarded", () => {
    expect(source).toContain("force: false");
    expect(source).not.toMatch(/kind:\s*"deinit"[\s\S]{0,80}force:\s*true/);
    expect(source).toContain("isDestructiveSubmoduleChange");
    expect(source).toContain("Confirm deinit");
  });

  it("disarms a pending destructive confirm when the repository changes", () => {
    // `armed` names a row, not a repository, so a second click after a tab
    // switch would otherwise confirm an action armed against the old tab.
    const reset = source.slice(source.indexOf("$effect(() => {\n    const path = repoPath;"), source.indexOf("function resetForRepository"));
    expect(reset).toContain("untrack(() => resetForRepository(path))");
    const body = source.slice(source.indexOf("function resetForRepository"), source.indexOf("stashMessage = \"\";"));
    expect(body).toContain("armed = null;");
    // Arming and confirming are both clicks on the active repository; neither awaits a prompt.
    const flows = source.slice(source.indexOf("function activateStash"), source.indexOf("function submitAddRemote"));
    expect(flows).not.toContain("askConfirm");
  });

  it("defers CodeViewer via module-scoped LazyView for stash previews so the initial main bundle stays lean", () => {
    expect(source).toContain('const loadCodeViewer: ViewLoader = () => import("./files/CodeViewer.svelte");');
    expect(source).toContain('<LazyView load={loadCodeViewer} name="Stash preview"');
    expect(source).not.toContain('import CodeViewer from "./files/CodeViewer.svelte"');
  });
});

describe("RepoPanel repository config and local exclude", () => {
  it("renders both the Repository Config and Local Exclude cards", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Repository Config");
    expect(body).toContain("Local Exclude");
  });

  it("loads config and exclude independently inside load() and invokes all five store methods", () => {
    const loadBlock = source.slice(source.indexOf("await Promise.all(["));
    const parallel = loadBlock.slice(0, loadBlock.indexOf("]);"));
    expect(parallel).toContain("repoStore.listRepoConfig()");
    expect(parallel).toContain("repoStore.readGitExclude()");
    expect(source).toContain("repoStore.setRepoConfig");
    expect(source).toContain("repoStore.unsetRepoConfig");
    expect(source).toContain("repoStore.writeGitExclude");
  });

  it("refreshes pullRebaseConfig after saving or unsetting pull.rebase", () => {
    expect(source).toContain('if (outcome.ok && key === "pull.rebase")');
    expect(source).toContain("await refreshPullRebaseConfig();");
    expect(source).toContain("pullRebaseConfig = await repoStore.pullRebaseConfig();");
  });

  it("includes error arms before loaded flags for config and exclude headers", () => {
    for (const name of ["config", "exclude"]) {
      const at = source.indexOf(`{${name}Error ? "Couldn't read ${name}"`);
      expect(at, `${name} header has no error arm`).toBeGreaterThan(-1);
      const span = source.slice(source.lastIndexOf("<span", at), source.indexOf("</span>", at));
      expect(span.indexOf(`${name}Error ?`)).toBeLessThan(span.indexOf(`${name}Loaded ?`));
      expect(span).toContain("text-danger");
    }
  });
});

describe("RepoPanel fetch options bar", () => {
  it("renders remote selector and all five fetch option controls", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("All remotes");
    expect(body).toContain("Prune");
    expect(body).toContain("Tags");
    expect(body).toContain("Prune tags");
    expect(body).toContain("Deepen");
    expect(body).toContain("Unshallow");
  });

  it("forwards all five fetch options through repoStore.fetch", () => {
    expect(source).toContain("prune: fetchPruneTags ? true : fetchPrune");
    expect(source).toContain("tags: fetchTags");
    expect(source).toContain("prune_tags: fetchPruneTags");
    expect(source).toContain("deepen: fetchUnshallow ? null : parsedFetchDeepen");
    expect(source).toContain("unshallow: fetchUnshallow");
    expect(source).toContain("repoStore.fetch(fetchRemote || undefined, undefined, options)");
  });

  it("offers deepen and unshallow only for a named remote", () => {
    // `git fetch --all` does not pass depth options on to each remote's fetch.
    expect(source).toContain('const fetchDepthAvailable = $derived(fetchRemote !== "")');
    expect(source).toContain("fetchUnshallow || !fetchDepthAvailable ? null : parseFetchDeepen(fetchDeepen)");
    expect(source).toContain("unshallow: fetchUnshallow && fetchDepthAvailable");
    expect(source).toContain("disabled={busy !== null || !fetchDepthAvailable || fetchUnshallow}");
    expect(source).toContain("disabled={busy !== null || !fetchDepthAvailable}");
  });

  it("offers Prune tags only for one remote, and starts with it off and disabled", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Choose one remote to prune tags");
    expect(source).toContain('const fetchPruneTags = $derived(pruneTagsTicked && fetchRemote !== "")');
  });

  it("asks before a fetch that deletes tags and says which", () => {
    const body = source.slice(source.indexOf("async function fetchWithOptions()"));
    const fetch = body.indexOf("repoStore.fetch(");
    expect(body.indexOf("await confirmPruneTags()")).toBeLessThan(fetch);
    expect(body.indexOf("if (confirmed === null) return;")).toBeLessThan(fetch);
    expect(source).toContain("pruneTagsConsequence(shownPruneTags)");
    expect(source).toContain('"Confirm fetch and delete tags"');
  });

  it("validates deepen counts against 1..=MAX_FETCH_DEEPEN", () => {
    expect(parseFetchDeepen("")).toBeNull();
    expect(parseFetchDeepen("  ")).toBeNull();
    expect(parseFetchDeepen(null)).toBeNull();
    expect(parseFetchDeepen("1")).toBe(1);
    expect(parseFetchDeepen(String(MAX_FETCH_DEEPEN))).toBe(MAX_FETCH_DEEPEN);
    expect(parseFetchDeepen("0")).toBe("invalid");
    expect(parseFetchDeepen("-3")).toBe("invalid");
    expect(parseFetchDeepen("1.5")).toBe("invalid");
    expect(parseFetchDeepen(String(MAX_FETCH_DEEPEN + 1))).toBe("invalid");
    expect(parseFetchDeepen("abc")).toBe("invalid");
  });
});

describe("RepoPanel stash staged-only and bulk clear", () => {
  it("renders the Staged changes only checkbox and Clear all button", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Staged changes only");
    expect(body).toContain("Clear all");
  });

  it("clears and disables includeUntracked and keepIndex when stagedOnly is checked, and resets on repo switch", () => {
    expect(source).toContain("stagedOnly = false;");
    expect(source).toContain("staged_only: stagedOnly,");
    expect(source).toContain("disabled={busy !== null || stagedOnly}");
    const resetBlock = source.slice(
      source.indexOf("function resetForRepository("),
      source.indexOf("function previewStash("),
    );
    expect(resetBlock).toContain("armed = null;");
    expect(resetBlock).toContain("stagedOnly = false;");
  });

  it("arms bulk clear before calling repoStore.stashClear and disables it when failed or empty", () => {
    expect(source).toContain('{ kind: "stash-clear"; key: string; topOid: string }');
    expect(source).toContain("repoStore.stashClear(top.oid)");
    expect(source).toContain("disabled={busy !== null || stashFailed || stashEntries.length === 0}");
  });
});
