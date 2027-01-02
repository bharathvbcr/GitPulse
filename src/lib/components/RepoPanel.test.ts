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

  it("resets all remote form state unconditionally on every repository switch", () => {
    const resetBeforeGuard = source.slice(
      source.indexOf("function resetForRepository"),
      source.indexOf("if (!path)"),
    );
    for (const line of [
      'addName = "";',
      'addUrl = "";',
      "addError = null;",
      "editingRemote = null;",
      'editUrl = "";',
      "editError = null;",
      "editPush = false;",
      "editDropCredentials = false;",
      "renamingRemote = null;",
      'renameTo = "";',
      "renameError = null;",
    ]) {
      expect(resetBeforeGuard, `resetForRepository must reset ${line} before if (!path)`).toContain(line);
    }
  });

  it("isolates Set URL validation errors in editError and renders them inline", () => {
    expect(source).toContain("let editError = $state<string | null>(null);");
    const submitSetUrl = source.slice(
      source.indexOf("function submitSetUrl"),
      source.indexOf("function submitRename"),
    );
    expect(submitSetUrl).toContain("editError = urlErr;");
    expect(submitSetUrl).toContain("editError = null;");
    expect(submitSetUrl).toContain('if (armed?.kind === "remote") armed = null;');
    expect(submitSetUrl).not.toContain("addError");

    const setUrlSection = source.slice(
      source.indexOf("{#if editingRemote === remote.name}"),
      source.indexOf("{#if renamingRemote === remote.name}"),
    );
    expect(setUrlSection).toContain('<p role="alert" class="mt-1 text-meta text-danger">{editError}</p>');

    // Opening Set URL, toggling Fetch/Push URL, and switching to Rename all clear editError.
    const setUrlOpen = source.slice(
      source.indexOf("editingRemote = remote.name;"),
      source.indexOf("Set URL"),
    );
    expect(setUrlOpen).toContain("editError = null;");

    const fetchToggle = setUrlSection.slice(
      setUrlSection.indexOf("editPush = false;"),
      setUrlSection.indexOf("Fetch URL"),
    );
    expect(fetchToggle).toContain("editError = null;");

    const pushToggle = setUrlSection.slice(
      setUrlSection.indexOf("editPush = true;"),
      setUrlSection.indexOf("Push URL"),
    );
    expect(pushToggle).toContain("editError = null;");

    const renameOpen = source.slice(
      source.indexOf("renamingRemote = remote.name;"),
      source.indexOf("Rename\n"),
    );
    expect(renameOpen).toContain("resetEditRemote()");
  });

  it("closes the Set URL form on successful save, Cancel button, and Escape key", () => {
    const activate = source.slice(
      source.indexOf("function activateRemote"),
      source.indexOf("function activateSubmodule"),
    );
    expect(activate).toContain('if (outcome.ok && change.kind === "seturl" && repoPath === path)');
    expect(activate).toContain("resetEditRemote()");

    const cancel = source.slice(
      source.indexOf("function cancelEditRemote"),
      source.indexOf("function activateRemote"),
    );
    expect(cancel).toContain("resetEditRemote()");
    expect(cancel).toContain('if (armed?.kind === "remote") armed = null;');

    const setUrlSection = source.slice(
      source.indexOf("{#if editingRemote === remote.name}"),
      source.indexOf("{#if renamingRemote === remote.name}"),
    );
    expect(setUrlSection).toContain("onclick={cancelEditRemote}");
    expect(setUrlSection).toContain('e.key === "Escape"');
    expect(setUrlSection).toContain("cancelEditRemote()");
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

  it("shows tracked branch badge and inline branch/URL editors disabled for orphans", () => {
    expect(source).toContain("{#if sub.branch}");
    expect(source).toContain('kind: "setbranch"');
    expect(source).toContain('kind: "seturl"');
    expect(source).toContain("Reset to default");
    expect(source).toContain("Sync submodule URL recursively");
    expect(source).toContain("disabled={busy !== null || sub.orphaned}");
    expect(source).toContain("submitSubmoduleBranch");
    expect(source).toContain("resetSubmoduleBranch");
    expect(source).toContain("submitSubmoduleUrl");
  });

  it("adds a submodule through the store, and forgets the form when the repository changes", () => {
    const { body } = render(RepoPanel);
    for (const label of ["Submodule URL", "Submodule folder", "Submodule branch, optional", "Add submodule"]) {
      expect(body).toContain(label);
    }
    const submit = source.slice(source.indexOf("function submitAddSubmodule"), source.indexOf("function submitAddRemote"));
    expect(submit.indexOf("submoduleAddProblem(")).toBeLessThan(submit.indexOf("repoStore.submoduleChange("));
    const reset = source.slice(source.indexOf("function resetForRepository"), source.indexOf("stashMessage = \"\";"));
    for (const line of ['addSubUrl = "";', 'addSubPath = "";', 'addSubBranch = "";', "addSubError = null;"]) {
      expect(reset).toContain(line);
    }
  });

  it("updates one submodule from its remote, after a second click, without its nested ones", () => {
    expect(source).toContain('kind: "update", path: sub.path, recursive: false, remote: true');
    expect(source).toContain("Confirm update");
    expect(source).toContain("canUpdateFromRemote(sub)");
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

describe("RepoPanel push options bar", () => {
  it("renders Follow tags, Atomic, and Push controls", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Follow tags");
    expect(body).toContain("Atomic");
    expect(body).toContain("Push");
  });

  it("forwards push options through repoStore.push and disables Push when busy, detached, or missing remotes", () => {
    expect(source).toContain("follow_tags: pushFollowTags");
    expect(source).toContain("atomic: pushAtomic");
    expect(source).toContain("repoStore.push(undefined, undefined, false, undefined, undefined, options)");
    expect(source).toContain("disabled={busy !== null || !$repoStore.currentBranch || remotes.length === 0}");
  });

  it("resets both push checkboxes inside resetForRepository", () => {
    const resetBlock = source.slice(
      source.indexOf("function resetForRepository("),
      source.indexOf("void load();", source.indexOf("function resetForRepository(")),
    );
    expect(resetBlock).toContain("pushFollowTags = false;");
    expect(resetBlock).toContain("pushAtomic = false;");
  });
});

describe("RepoPanel stash of staged changes only", () => {
  it("offers it once, beside the other stash options", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Only staged changes");
    expect(source.match(/label="Only staged changes"/g)).toHaveLength(1);
  });

  it("sends it with every other option off, and shows what the backend says", () => {
    expect(source).toContain("{ include_untracked: false, keep_index: false, paths: [], staged_only: true }");
    expect(source).toContain("toastStore.info(outcome.output)");
  });

  it("says in the form what Apply and Pop bring back", () => {
    expect(source).toContain("Apply or Pop brings the stashed changes back unstaged; new files stay staged.");
  });
});

describe("RepoPanel reading a stash", () => {
  it("opens an entry in the diff viewer by object id, beside the quick preview", () => {
    expect(source).toContain("repoStore.selectStashDiff(entry.oid)");
    expect(source).toContain("Open in Diff lists every file");
    expect(source).toContain("previewStash(entry)");
  });
});

describe("RepoPanel bringing a stash back", () => {
  it("offers the staged state for apply and pop, off until it is ticked", () => {
    expect(source).toContain("let restoreIndex = $state(false);");
    expect(source).toContain('label="Restore staged state (--index)"');
    expect(source).toContain('restoreIndex && action !== "drop" ? { restoreIndex } : {}');
  });

  it("names the branch before it makes one, and says what that does", () => {
    const form = source.slice(source.indexOf("{#if branchingKey === stashEntryKey(entry)}"), source.indexOf("{#if previewKey === stashEntryKey(entry)}"));
    expect(form).toContain('stashActionConsequence("branch")');
    expect(form).toContain("disabled={busy !== null || !stashBranchName.trim()}");
    expect(source).toContain('repoStore.stashAction("branch", entry, { branchName })');
  });

  it("forgets both when the repository changes", () => {
    const reset = source.slice(source.indexOf("function resetForRepository"), source.indexOf("if (!path)"));
    for (const line of ["restoreIndex = false;", "branchingKey = null;", 'stashBranchName = "";']) {
      expect(reset).toContain(line);
    }
  });
});

describe("RepoPanel clearing the stash list", () => {
  const clearing = source.slice(source.indexOf("async function clearStashes"), source.indexOf("async function bringBack"));

  it("asks with the number on screen, and clears only what was shown", () => {
    expect(clearing.indexOf("const shown = stashEntries;")).toBeLessThan(clearing.indexOf("askConfirm("));
    expect(clearing.indexOf("captureTarget()")).toBeLessThan(clearing.indexOf("askConfirm("));
    expect(clearing).toContain("message: clearQuestion(shown.length)");
    expect(clearing).toContain("if (!agreed) return;");
    expect(clearing.indexOf("askConfirm(")).toBeLessThan(clearing.indexOf("repoStore.stashClear(shown, target)"));
  });

  it("does not offer it for a list that could not be read as a whole", () => {
    expect(source).toContain("{#if stashEntries.length > 0 && !stashFailed}");
    expect(source).toContain("disabled={busy !== null || $repoStore.stashTruncated}");
  });

  it("shows every backup with the line that removes it, and the button while something is missing", () => {
    const row = source.slice(source.indexOf("{#each stashBackups.backups as backup"), source.indexOf("{#if stashBackups.truncated}"));
    expect(row).toContain("{removalLine(backup)}");
    expect(row.indexOf("{:else if backup.missing > 0}")).toBeLessThan(row.indexOf("bringBack(backup)"));
    expect(source).toContain("{BACKUPS_STAY}");
  });
});

describe("RepoPanel sparse checkout", () => {
  it("renders the Sparse Checkout heading", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Sparse Checkout");
  });

  it("loads sparse-checkout status independently and resets state on repository switch", () => {
    const loadBlock = source.slice(source.indexOf("await Promise.all(["));
    expect(loadBlock.slice(0, loadBlock.indexOf("]);"))).toContain("repoStore.sparseCheckoutStatus()");
    const reset = source.slice(source.indexOf("function resetForRepository"), source.indexOf("if (!path)"));
    expect(reset).toContain("sparseStatus =");
    expect(reset).toContain("sparseError = null;");
    expect(reset).toContain("sparseLoaded = false;");
    expect(reset).toContain('sparsePathInput = "";');
  });

  it("validates folder paths before calling sparseCheckoutAdd or sparseCheckoutSet", () => {
    expect(source).toContain("parseSparsePathInput(");
    expect(source).toContain("repoStore.sparseCheckoutAdd(");
    expect(source).toContain("repoStore.sparseCheckoutSet(");
  });

  it("requires two-stage confirmation before disabling sparse checkout", () => {
    expect(source).toContain('kind: "sparse-disable"');
    expect(source).toContain("Confirm disable");
    expect(source).toContain("sparseDisableConsequence(");
    expect(source).toContain("repoStore.sparseCheckoutDisable()");
  });

  it("displays non-cone patterns read-only and warns before switching to cone mode", () => {
    expect(source).toContain("!sparseStatus.cone_mode");
    expect(source).toContain("sparseSwitchToConeConsequence(");
    expect(source).toContain('kind: "sparse-cone-switch"');
  });
});

describe("RepoPanel Git LFS controls", () => {
  it("renders the Git LFS heading", () => {
    const { body } = render(RepoPanel);
    expect(body).toContain("Git LFS");
  });

  it("loads status independently in load() without stalling on remote locks, and invokes all six LFS store actions", () => {
    const loadBlock = source.slice(source.indexOf("await Promise.all(["));
    const parallel = loadBlock.slice(0, loadBlock.indexOf("]);"));
    expect(parallel).toContain("repoStore.lfsStatus()");
    expect(parallel).not.toContain("repoStore.lfsListLocks()");

    expect(source).toContain("repoStore.lfsTrack");
    expect(source).toContain("repoStore.lfsUntrack");
    expect(source).toContain("repoStore.lfsListLocks");
    expect(source).toContain("repoStore.lfsLock");
    expect(source).toContain("repoStore.lfsUnlock");
  });

  it("renders a non-blocking unavailable state when git-lfs is absent and truncation banners when lists are capped", () => {
    expect(source).toContain("lfsStatus && !lfsStatus.installed");
    expect(source).toContain("Git LFS is not installed on this machine.");
    expect(source).toContain("lfsStatus.files_truncated");
    expect(source).toContain("Showing {lfsStatus.files.length} of {lfsStatus.total_files} tracked files.");
    expect(source).toContain("lfsLocks.truncated");
    expect(source).toContain("Showing {lfsLocks.locks.length} of {lfsLocks.total} locks.");
  });

  it("gates untrack and force unlock behind the two-stage armed confirmation flow", () => {
    expect(source).toContain('kind: "lfs-untrack"');
    expect(source).toContain('kind: "lfs-force-unlock"');
    expect(source).toContain("Confirm untrack");
    expect(source).toContain("Confirm force unlock");
    expect(source).toContain("lfsUntrackConsequence(rule.pattern)");
    expect(source).toContain("lfsForceUnlockConsequence(lock.path)");
  });

  it("resets LFS state when switching repositories", () => {
    const reset = source.slice(source.indexOf("function resetForRepository"), source.indexOf("if (!path)"));
    for (const line of [
      "lfsLocksGuard?.cancel();",
      "lfsStatus = null;",
      "lfsLoaded = false;",
      "lfsLocks = null;",
      "lfsLocksLoaded = false;",
    ]) {
      expect(reset).toContain(line);
    }
  });
});
