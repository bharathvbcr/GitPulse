// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import "../src/app.css";
import { mount, tick } from "svelte";
import { get } from "svelte/store";
import { mockIPC } from "@tauri-apps/api/mocks";
import { repoStore } from "../src/lib/stores/repoStore";
import { invalidateRepoListing } from "../src/lib/files/repoListing";
import { themeStore } from "../src/lib/stores/themeStore";
import CommandPalette from "../src/lib/components/CommandPalette.svelte";
import { FRECENCY_KEY } from "../src/lib/palette/model";
import { graphStore } from "../src/lib/stores/graphStore";
import PromptModal from "../src/lib/components/PromptModal.svelte";
import { cancelPrompt, completePrompt } from "../src/lib/stores/modalStore";

const params = new URLSearchParams(location.search);
const results = [], crashes = [], calls = [], pending = new Map();
const branch = (name, current = false) => ({ name, is_current: current, is_remote: false, tip_commit_id: "abc123", ahead_count: 0, behind_count: 0, is_default: current, is_gone: false, last_commit_timestamp: 0, last_author: "Ada", last_summary: "Improve search", commits_ahead_of_base: 0, commits_behind_base: 0, additions: 0, deletions: 0, files_changed: 0 });
const symbol = (name, repo) => ({ symbol_name: name, file_path: `src/${name}.ts`, kind: "Function", span_start_line: 12, span_end_line: 18, source_span: "", score: 1, ...(repo ? { repo } : {}) });
// Complete CodeintelResponse, per src-tauri/src/codeintel/mod.rs. `source_freshness`
// is a mandatory object on the wire, and parseCodeintelResponse rejects a payload
// without one — omitting it made every symbol answer a FAILED read, so the fixture
// would have been testing the error path.
const response = items => ({ source_freshness: { fresh: true, generation_id: 1 }, available: true, reason: null, items, shown: items.length, total: items.length, truncated: false });
let failWorkspace = false, missingRegistry = false, partialWorkspace = false, failedRepo = false;
// The native index in miniature: enough to drive the page. How files rank is tested in Rust.
let holdFiles = null, staleOnce = false;
const copied = [];
const paletteFiles = async ({ query, offset, limit }) => {
  if (holdFiles) await holdFiles.promise;
  const known = query === "raedme" ? "readme" : query.toLowerCase();
  const hits = files.map(path => ({ path, at: path.toLowerCase().indexOf(known) })).filter(({ at }) => at >= 0)
    .map(({ path, at }) => ({ path, score: 800, positions: Array.from({ length: known.length }, (_, i) => at + i), reason: null }));
  const stale = staleOnce; staleOnce = false;
  return { hits: (stale ? [] : hits).slice(offset, offset + limit), total: stale ? 0 : hits.length, indexed: files.length, corrected: known === query.toLowerCase() ? null : known, stale };
};
const hold = () => { let release; const promise = new Promise(resolve => { release = resolve; }); holdFiles = { promise }; return () => { holdFiles = null; release(); }; };
let files = ["src/App.svelte", "src/lib/components/CommandPalette.svelte", "README.md"];
const fixture = {
 cmd_resolve_repo: a => { if(failedRepo) throw Error("Repository missing"); return { path: a.path, name: "GitPulse", is_bare: false }; },
 cmd_list_branches: () => [branch("main", true), branch("feature/palette"), { ...branch("origin/remote-only"), is_remote: true, remote_name: "origin" }],
 cmd_checkout_branch: () => ({ detached: false }),
 cmd_get_status: () => [], cmd_list_tags: () => ({ tags: [], truncated: false }), cmd_stash_list: () => ({ entries: [], truncated: false }),
 cmd_watch_repo: () => null, cmd_unwatch_repo: () => null, cmd_set_recent_menu: () => null,
 cmd_repo_operation: () => null,
 cmd_branch_stats: () => ({ updates: [], capped: false, compute_failures: 0, compared_to: "main" }),
 cmd_get_commit_graph: () => ({ rows: [], refs: [], head_id: null, has_more: false }),
 cmd_workspace_sync: () => ({ repos: [] }),
 cmd_workspace_list: () => ({ version: 1, registry_root: "/fixture/GitPulse", registry_path: "fixture", repos: missingRegistry ? [] : [{ name: "other", root: "/fixture/other", db: "", db_path: "" }] }),
 cmd_list_repo_files: () => files,
 cmd_palette_files: paletteFiles, cmd_palette_warm: () => files.length,
 cmd_search_content: ({ pattern }) => ({ matches: pattern === "needle" ? [{ path: "src/hay.ts", line: 7, column: 3, text: "  a needle here", text_clipped: false }] : [], files: 1, truncated: false, truncated_reason: null, revision: null }),
 cmd_codeintel_cancel: () => null,
 cmd_create_branch: () => "", cmd_fetch: () => "",
 cmd_codeintel_search: a => new Promise(resolve => pending.set(a.query, resolve)),
 cmd_workspace_search: () => { if (failWorkspace) throw Error("Workspace offline"); return { items: [symbol("workspaceResult", "other")], shown: 1, total: partialWorkspace ? 75 : 1, hidden: partialWorkspace ? 74 : 0, truncated: partialWorkspace, unavailable: partialWorkspace ? [{repo:"unavailable-repo",reason:"Index missing"}] : [], repos_queried: 1, semantic: false }; },
};
mockIPC((cmd, args) => { calls.push({ cmd, args }); if (fixture[cmd]) return fixture[cmd](args); throw Error(`Unconfigured command: ${cmd}`); }, { shouldMockEvents: true });
themeStore.setTheme(params.get("theme") === "light" ? "light" : "dark");
await repoStore.openRepo("/fixture/GitPulse");
const opener = document.getElementById("opener");
const root = document.getElementById("app");
opener.onclick = () => window.dispatchEvent(new CustomEvent("gitpulse:palette"));
mount(CommandPalette, { target: root });
const promptRoot = document.createElement("div"); document.body.append(promptRoot);
mount(PromptModal, { target: promptRoot });
const settle = async () => { await tick(); await new Promise(resolve => setTimeout(resolve, 30)); await tick(); };
const waitFor = async predicate => { for (let i=0;i<150;i++) { if(predicate()) return; await settle(); } throw Error("Timed out waiting for palette state"); };
const input = () => root.querySelector("input");
// The exit is a <=70 ms transition, so "closed" is a condition to wait on, bounded by waitFor.
const closed = () => waitFor(() => !input()).catch(() => undefined);
const check = (name, pass) => results.push({ name, pass: Boolean(pass) });
const type = async value => { input().value = value; input().dispatchEvent(new Event("input", { bubbles: true })); await settle(); };
// The enter and exit are <=70 ms transitions, but they run on the page's frame clock, so on a runner
// without a GPU they outlast any fixed sleep, and the card stays in the DOM for a frame after its exit
// animation has finished. A palette opened while the last one is still leaving keeps its input but not
// the focus, and then every key goes to the opener. Idle is: nothing in the palette is animating, and
// either no input remains or the one that does holds the focus (a leaving card has already lost it).
// Looping animations (a caret, a spinner) are not transitions. Bounded by waitFor.
const transitioning = () => document.getAnimations().some(a => a.playState === "running" && a.effect?.target && root.contains(a.effect.target) && Number.isFinite(a.effect.getTiming().iterations));
const idle = () => waitFor(() => !transitioning() && (!input() || document.activeElement === input())).catch(() => undefined);
const open = async () => { await new Promise(resolve => setTimeout(resolve, 90)); await idle(); opener.focus(); opener.click(); await settle(); };
const key = async (value, opts = {}) => { (document.activeElement ?? window).dispatchEvent(new KeyboardEvent("keydown", { key: value, bubbles: true, cancelable: true, ...opts })); await settle(); };
const option = text => [...root.querySelectorAll("[role=option]")].find(el => el.textContent.includes(text));
window.addEventListener("error", e => crashes.push(e.message));
window.addEventListener("unhandledrejection", e => crashes.push(String(e.reason)));
await settle();
await open();
if (params.has("check")) {
 try {
  check("palette opens focused", document.activeElement === input());
  await type("?"); option("Type #").click(); await settle();
  check("help changes mode without closing", Boolean(input()) && input().value === "#");
  await open(); await type(":older"); await waitFor(() => pending.has("older"));
  await type(":newer"); await waitFor(() => pending.has("newer"));
  pending.get("newer")(response([symbol("newer")])); await waitFor(() => option("newer"));
  pending.get("older")(response([symbol("older")])); await settle();
  check("older symbol responses cannot replace current results", Boolean(option("newer")) && !option("older"));
  failWorkspace = true; await type("::offline"); await settle(); await new Promise(resolve => setTimeout(resolve, 300)); await settle();
  check("workspace failure is visible", /failed|offline/i.test(root.textContent));
  failWorkspace = false; await type("::working"); await waitFor(() => option("workspaceResult")); option("workspaceResult").click(); await settle();
  check("workspace hit opens the registered repository", get(repoStore).currentPath === "/fixture/other");
  check("workspace hit selects its file", get(repoStore).selectedFilePath === "src/workspaceResult.ts" && get(repoStore).viewSections.code === "explorer");
  // Such a row closes the palette when its answer is there. Opened again in that moment, the palette
  // keeps its input but not the focus: typing goes on working, and every key goes to the opener.
  await closed(); await open(); await key("Escape"); await closed(); check("Escape restores the opener's focus", document.activeElement === opener && !input());
  await key("k", { metaKey: true }); check("keyboard shortcut opens after first mount", Boolean(input()));
  await key("k", { metaKey: true }); await closed(); check("keyboard shortcut toggles closed exactly once", !input());
  await open(); await type("Open Settings"); await key("Enter", { isComposing: true });
  check("IME Enter cannot execute a command", Boolean(input()));
  await type("@"); check("current branch is visibly unavailable", option("main")?.getAttribute("aria-disabled") === "true");
  option("main").click(); await settle(); check("disabled rows keep the palette open", Boolean(input()) && !calls.some(c => c.cmd === "cmd_checkout_branch"));
  option("origin/remote-only").click(); await settle();
  check("a remote branch row keeps its remote when checked out, so a same-named local branch of another remote is never taken for it", calls.filter(c => c.cmd === "cmd_checkout_branch").map(c => c.args.branchName).join() === "origin/remote-only");
  await closed(); await open(); await type("qckcmt"); check("fuzzy aliases find Quick commit", Boolean(option("Quick commit")));
  check("clean-tree Quick commit explains why it cannot run", option("Quick commit")?.textContent.includes("Nothing to commit"));
  files = Array.from({ length: 125 }, (_, i) => `src/file-${String(i).padStart(3,"0")}.ts`);
  // The fixture changed the tree without a status or HEAD change, which the real backend never does.
  invalidateRepoListing();
  await type("/"); await waitFor(() => option("file-000.ts"));
  check("large file lists render only the first page", root.querySelectorAll("[role=option]").length === 50 && root.textContent.includes("1–50 of 125 results"));
  await waitFor(() => root.querySelector("[role=listbox]")?.hasAttribute("data-gp-fade")).catch(() => undefined);
  check("a result list that overflows fades the edge it clips, with scroll padding for the active row", /^y-/.test(root.querySelector("[role=listbox]")?.getAttribute("data-gp-fade") ?? "") && parseFloat(getComputedStyle(root.querySelector("[role=listbox]")).scrollPaddingTop) >= 16);
  // Keys go to whatever holds the focus. This row failed in three of twelve Linux runs with the two after it,
  // while typing (which needs no focus) went on working, so a failure says where the focus was.
  const focusNote = () => document.activeElement === input() ? "" : ` (the focus was on ${document.activeElement ? `${document.activeElement.tagName.toLowerCase()}${document.activeElement.id ? `#${document.activeElement.id}` : ""}` : "nothing"}, not on the palette's input)`;
  await key("PageDown");
  { const paged = root.textContent.includes("51–100 of 125 results") && Boolean(option("file-050.ts")); check(`PageDown reaches the next page${paged ? "" : focusNote()}`, paged); }
  await key("End"); check("End highlights the final visible option", input().getAttribute("aria-activedescendant") === "palette-option-49");
  await key("PageDown"); check("last result page remains reachable", Boolean(option("file-124.ts")) && root.querySelectorAll("[role=option]").length === 25);
  await type("/file-124.ts"); check("filtering searches the entire file inventory", Boolean(option("file-124.ts")) && root.textContent.includes("1–1 of 1 results"));
  check("typing never lists the repository's files in the page", !calls.some(c => c.cmd === "cmd_list_repo_files"));
  await type("/no-such-file"); check("empty results never reference a missing active descendant", !input().hasAttribute("aria-activedescendant") && root.textContent.includes("No matching results"));
  await type("/file-124.ts"); await key("Enter"); await closed(); check("file results open Explorer with the right path", !input() && get(repoStore).selectedFilePath === "src/file-124.ts");
  // The mixed list: one box over commands, files, branches, symbols and text.
  await open(); check("an empty palette suggests before anything is typed", [...root.querySelectorAll(".palette-group")].length >= 1);
  files = ["src/needle.ts", "README.md", ...files.slice(0, 20)];
  await type("needle"); await waitFor(() => option("a needle here"));
  check("one query finds files and text under their own headings", ["Files", "Text in files"].every(name => [...root.querySelectorAll(".palette-group")].some(el => el.textContent === name)));
  check("the mixed list marks what matched", option("needle.ts").querySelector("b")?.textContent === "needle");
  option("a needle here").click(); await closed(); check("a text match opens its file", get(repoStore).selectedFilePath === "src/hay.ts");
  await open(); await key("ArrowUp"); check("Up in an empty field brings the last query back", input().value === "needle");
  await type("/raedme"); await waitFor(() => option("README.md"));
  check("a misspelt file is found and the correction is said", /Showing readme/.test(root.textContent));
  await type("pul"); check("an ordinary prefix finds its command", Boolean(option("Pull")));
  await type("setitngs"); check("a misspelt command is found", Boolean(option("Open Settings")) && /Showing settings/.test(root.textContent));
  // Enter typed ahead of the answer opens what was typed, not what was on screen.
  await type("/file-001"); await waitFor(() => option("file-001.ts"));
  { const release = hold(); await type("/file-002"); await key("Enter");
    check("Enter waits while the files on screen answer an older query", Boolean(input()) && Boolean(option("file-001.ts")) && get(repoStore).selectedFilePath !== "src/file-001.ts");
    release(); await closed(); check("and then opens the file that was typed", get(repoStore).selectedFilePath === "src/file-002.ts"); }
  await open(); await type("/file-001"); await waitFor(() => option("file-001.ts"));
  { const release = hold(); await type("/file-003"); await key("Enter"); await type("/file-004"); release(); await settle(); await settle();
    check("typing on cancels a waiting Enter", Boolean(input()) && Boolean(option("file-004.ts")) && get(repoStore).selectedFilePath === "src/file-002.ts"); }
  { const release = hold(); await type("pusher"); await key("Enter"); release(); await settle(); await settle();
    check("a waiting Enter never falls through to a command that was not under it", Boolean(input()) && !calls.some(c => /push/.test(c.cmd))); }
  { const before = calls.filter(c => c.cmd === "cmd_fetch").length; const fetched = () => calls.filter(c => c.cmd === "cmd_fetch").length - before;
    await type("fecth"); await waitFor(() => option("Fetch all remotes")); await key("Enter");
    check("a guess at a command that changes the repository asks for a second Enter", Boolean(input()) && fetched() === 0 && root.textContent.includes("Press Enter again"));
    await key("Enter"); await closed(); check("and the second Enter runs it", fetched() === 1); await open(); }
  await type("/file"); await waitFor(() => option("file-001.ts"));
  { const release = hold(); await type("/file-0"); await key("Enter"); await key("PageDown"); release(); await settle(); await settle();
    check("paging cancels a waiting Enter", Boolean(input()) && get(repoStore).selectedFilePath === "src/file-002.ts"); }
  staleOnce = true; await type("/file-005"); await waitFor(() => option("file-005.ts"));
  check("an answer from an old listing is replaced by a fresh one", calls.some(c => c.cmd === "cmd_palette_warm"));
  window.__gpStubs.set("clipboard", { writeText: async text => { copied.push(text); } });
  await type("/file-005.ts:12"); await waitFor(() => option("file-005.ts")); await key("Enter", { shiftKey: true }); await closed();
  check("Shift+Enter copies the path with its line", copied.join() === "src/file-005.ts:12" && !input());
  await open(); await type("/file-005.ts:12"); await waitFor(() => option("file-005.ts")); await key("Enter", { ctrlKey: true }); await settle();
  check("Ctrl+Enter asks for the editor at that line", calls.some(c => /editor/i.test(c.cmd) && JSON.stringify(c.args).includes("src/file-005.ts") && JSON.stringify(c.args).includes("12")));
  await key("Escape"); await closed(); await open(); await type("branch"); await key("n", { ctrlKey: true }); check("Ctrl+N moves down the list", input().getAttribute("aria-activedescendant") === "palette-option-1");
  await key("p", { ctrlKey: true }); check("Ctrl+P moves up the list", input().getAttribute("aria-activedescendant") === "palette-option-0");
  await key("Escape"); await closed();
  await open(); await type(":closing"); await key("Escape"); await new Promise(resolve => setTimeout(resolve, 250));
  check("closing cancels a queued search", !pending.has("closing"));
  await open(); await type(":switch-mode"); await waitFor(() => pending.has("switch-mode")); await type("Open Settings");
  pending.get("switch-mode")(response([symbol("stale-after-mode-switch")])); await settle();
  check("a mode change invalidates in-flight results", Boolean(option("Open Settings")) && !option("stale-after-mode-switch"));
  await type(":switch-repo"); await waitFor(() => pending.has("switch-repo"));
  const oldResolve = pending.get("switch-repo"); await repoStore.openRepo("/fixture/different"); await settle();
  oldResolve(response([symbol("stale-repo-result")])); await settle();
  check("repository changes invalidate prior symbol results", !option("stale-repo-result"));
  await type("::missing"); missingRegistry = true; await waitFor(() => option("workspaceResult"));
  check("unresolvable workspace hits are disabled", option("workspaceResult").getAttribute("aria-disabled") === "true");
  option("workspaceResult").click(); await settle(); check("unresolvable hits cannot change the active file", get(repoStore).currentPath === "/fixture/different" && get(repoStore).selectedFilePath !== "src/workspaceResult.ts");
  missingRegistry = false; partialWorkspace = true; await type("::partial"); await waitFor(() => root.textContent.includes("1 of 75"));
  check("partial workspace results retain coverage and failure notices", Boolean(option("workspaceResult")) && root.textContent.includes("unavailable-repo: Index missing"));
  partialWorkspace = false; failedRepo = true; option("workspaceResult").click(); await waitFor(() => root.querySelector("[role=alert]"));
  check("failed workspace activation leaves recovery in the palette", Boolean(input()) && get(repoStore).currentPath === "/fixture/different"); failedRepo = false;
  await type("Refresh repository status");
  const realRefresh = repoStore.refresh; let finishRefresh; let refreshCalls = 0;
  repoStore.refresh = () => { refreshCalls++; return new Promise(resolve => { finishRefresh = resolve; }); };
  await key("Enter"); await key("Enter"); check("repeated Enter starts only one action", refreshCalls === 1 && root.textContent.includes("Action in progress"));
  finishRefresh({ok:false,error:"Fixture action refused"}); await settle();
  check("refused actions remain visible with an error", root.querySelector("[role=alert]")?.textContent.includes("Fixture action refused") && Boolean(input()));
  repoStore.refresh = realRefresh;
  await type("Create branch"); await key("Enter"); await waitFor(() => promptRoot.querySelector("input"));
  check("follow-on prompts receive focus after the palette closes", !input() && document.activeElement === promptRoot.querySelector("input"));
  await key("k", { metaKey: true }); check("the palette cannot cover an active prompt", !input());
  cancelPrompt(); await waitFor(() => !promptRoot.querySelector('[aria-modal="true"]')); await open(); await waitFor(input);
  check("cancelled prompts do not record command use", !Object.hasOwn(JSON.parse(localStorage.getItem(FRECENCY_KEY) ?? "{}"), "new_branch"));
  // A name prompt raised in one repository is answered after another opened:
  // the branch is created in the repository the palette was built for, or not
  // at all, and never in the one now in front.
  const origin = get(repoStore).currentPath;
  await type("Create branch"); await key("Enter"); await waitFor(() => promptRoot.querySelector("input"));
  const createsBefore = calls.filter(c => c.cmd === "cmd_create_branch").length;
  await repoStore.openRepo("/fixture/branch-prompt-other"); await settle();
  completePrompt("from-palette"); await settle(); await new Promise(resolve => setTimeout(resolve, 200)); await settle();
  const created = calls.filter(c => c.cmd === "cmd_create_branch").slice(createsBefore);
  check("a branch named after the repository changed is never created in the one now in front", created.every(c => c.args.repoPath === origin) && !created.some(c => c.args.repoPath === "/fixture/branch-prompt-other"));
  check("and where it is created, it is the repository the palette was built for", created.length === 1 && created[0].args.branchName === "from-palette");
  await repoStore.openRepo(origin); await settle();
  // The answered prompt is still leaving, and the palette will not open over one.
  await waitFor(() => !promptRoot.querySelector('[aria-modal="true"]')); await open(); await type("Fetch all remotes");
  const fetchesBefore = calls.filter(c => c.cmd === "cmd_fetch").length;
  await key("Enter"); await settle(); await new Promise(resolve => setTimeout(resolve, 100));
  check("a palette command with no prompt runs in the repository in front, through the store", (f => f.length === 1 && f[0].args.repoPath === origin)(calls.filter(c => c.cmd === "cmd_fetch").slice(fetchesBefore)));
  // The command closes the palette when it has its answer. Until then the palette is idle and has the
  // focus, and what is typed into it is lost.
  await closed(); await open();
  await type("%");
  const activeRepoOption = [...root.querySelectorAll("[role=option]")].find(el => el.querySelector("[data-palette-badge]")?.textContent?.trim() === "Active");
  check("active repository row shows an Active badge while keeping its path visible", Boolean(activeRepoOption) && activeRepoOption.textContent.includes(origin) && activeRepoOption.getAttribute("aria-disabled") === "true");
  activeRepoOption?.click(); await settle();
  check("switching to the active repository shows inline feedback and keeps the palette open", Boolean(input()) && document.activeElement === input() && root.querySelector("[data-palette-notice]")?.textContent?.includes("Already on"));
  await key("Home");
  check("moving selection clears the inline notice", !root.querySelector("[data-palette-notice]"));
  await type("?"); check("help is filtered by its search text", Boolean(option("Type #")));
  await type("?workspace"); check("help search narrows the mode list", Boolean(option("Type ::")) && !option("Type #"));
  await key("Escape"); await closed(); localStorage.setItem(FRECENCY_KEY,"null"); await open(); check("malformed history cannot crash reopening", Boolean(input()));
  await type("@"); await key("Home"); check("Home highlights the first result", input().getAttribute("aria-activedescendant") === "palette-option-0");
  await key("Tab"); check("Tab stays inside the palette", root.contains(document.activeElement));
  await type("#"); graphStore.showRepo("/fixture/not-current"); await settle();
  check("commit search never uses a different repository's history", root.querySelectorAll("[role=option]").length === 0 && root.textContent.includes("History has not loaded"));
  await key("Escape");
  while(get(repoStore).openTabs.length) await repoStore.closeActiveTab();
  await open(); await type("Fetch all remotes"); check("repository actions explain the no-repository state", option("Fetch all remotes")?.getAttribute("aria-disabled") === "true" && root.textContent.includes("Open a repository first"));
  await type("fleet"); check("workspace Fleet remains available without a repository", option("Open Fleet")?.getAttribute("aria-disabled") === "false");
  await type("/"); check("file search offers repository recovery", root.textContent.includes("Choose a repository"));
  check("no uncaught runtime errors", crashes.length === 0);
 } catch (error) { check(String(error), false); }
 const result = { results, passed: results.filter(r => r.pass).length, total: results.length, crashes };
 document.documentElement.setAttribute("data-gp-result", encodeURIComponent(JSON.stringify(result)));
 document.getElementById("verdict").textContent = `${result.passed}/${result.total} checks passed`;
 if (params.has("report")) await fetch(params.get("report"), { method: "POST", body: document.documentElement.outerHTML });
}
