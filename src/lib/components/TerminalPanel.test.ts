import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TerminalPanel from "./TerminalPanel.svelte";
import DockHeader from "./DockHeader.svelte";
import { stripMarkupTags } from "../dom/markupText";
import { sessionCountLabel } from "../terminal/sessionList";

const headerProps = {
  section: "shell" as const,
  onSection: () => {},
  os: "linux" as const,
  repoName: "repo",
  repoPath: "/repo",
  sessionCountLabel: "",
  onToggleSessionList: () => {},
};

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "TerminalPanel.svelte"),
  "utf8",
);
// The dock's header row moved out of the panel into DockHeader.svelte; the
// assertions that used to read its markup from the panel read it from here.
const headerSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "DockHeader.svelte"),
  "utf8",
);

describe("TerminalPanel source contracts & safety hygiene", () => {
  // Rendered in harness/terminal.html: a Console command runs once,
  // tokenized, against this repository; one that does not tokenize is
  // refused before anything runs; a tab chord in the Console opens nothing;
  // an incomplete output states the backend's reason, or "reason unavailable"
  // without one, never an invented cap; Clear empties the output.
  it("hands Console launch requests to the Console", () => {
    expect(source).toContain("consoleLaunchRequests");
  });
  it("delegates every PTY session endpoint to TerminalSession", () => {
    // The strip owns which sessions exist, never how one talks to its shell.
    // Asserted as an absence so a session endpoint cannot creep back into the
    // panel and become a second owner of the PTY protocol.
    expect(source).toContain('import TerminalSession from "./TerminalSession.svelte";');
    for (const endpoint of [
      "cmd_terminal_spawn",
      "cmd_terminal_write",
      "cmd_terminal_resize",
      "cmd_terminal_kill",
    ]) {
      expect(source).not.toContain(endpoint);
    }
  });

  it("journals executed terminal actions into harnessStore", () => {
    expect(source).toContain("harnessStore.recordAction({");
  });

  it("attributes every terminal journal row to the repository that started it", () => {
    // Two here (Console run: succeeded, failed). The session-start row moved
    // to TerminalSession with the session; TerminalSession.test.ts holds it.
    const journalCalls = source.match(/harnessStore\.recordAction\(\{\s+repoPath,/g) ?? [];
    expect(journalCalls).toHaveLength(2);
  });

  it("offers a copy of each Console run", () => {
    expect(source).toContain("copyOutput");
  });
});

describe("TerminalPanel docked Explorer: double-click opens the Explorer page", () => {
  const dockSource = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "TerminalDock.svelte"),
    "utf8",
  );
  const asideStart = source.indexOf('data-testid="terminal-explorer-sidebar"');
  const asideTag = source.slice(source.lastIndexOf("<aside", asideStart), source.indexOf(">\n", asideStart));

  it("routes a double-click on the aside's empty space or title strip through the shared decision", () => {
    expect(source).toContain('import { opensExplorerPage } from "../files/explorerPageGesture"');
    expect(asideTag).toMatch(/ondblclick=\{\(event\) => \{\s*if \(onOpenExplorerPage && opensExplorerPage\(event\)\) onOpenExplorerPage\(\);\s*\}\}/);
    expect(source).toContain("onOpenExplorerPage?: () => void;");
  });

  it("offers the same move as a labelled button, only where a host can open the page", () => {
    const button = source.indexOf('data-testid="terminal-explorer-open-page"');
    expect(button).toBeGreaterThan(-1);
    expect(source.slice(source.lastIndexOf("{#if onOpenExplorerPage}", button), button)).not.toContain("{/if}");
    expect(source.slice(button, source.indexOf("</button>", button))).toContain('aria-label="Open the Explorer page"');
  });

  it("is given the page owner by the dock, the same call every other Explorer entry point makes", () => {
    expect(dockSource).toMatch(/function openExplorerPage\(\) \{\s*repoStore\.setActiveTab\("code", "explorer"\);\s*\}/);
    expect(dockSource).toContain("onOpenExplorerPage: openExplorerPage,");
  });
});

describe("TerminalPanel session ownership", () => {
  it("binds to the path it was given, not to the live currentPath", () => {
    // A hidden panel that still read $repoStore.currentPath would display
    // and journal against whichever repo the user had switched to, while its
    // PTY was still sitting in the worktree it was spawned in.
    expect(source).not.toContain("$repoStore.currentPath");
    expect(source).not.toContain("repoStore");
    expect(source).toContain("repoPath = null");
  });

  it("takes cross-repository navigation as a prop rather than reaching for the store", () => {
    // The Sessions list can jump to a shell running in another repository,
    // which means switching repository tabs — something this panel must not
    // do itself, because it cannot see the store that would tell it where it
    // is. The dock supplies the capability; this only renders the failure.
    expect(source).toContain("onGoToSession");
    expect(source).toContain("await onGoToSession(session)");
  });

  it("names each listed session by repository and checkout, matched by identity", () => {
    // Rows used to show `repoPath.split(...).pop()` — an agent worktree's
    // slug with no repository — and decided "other repository" by exact
    // string, so the panel's own checkout spelled differently read as
    // elsewhere. Both now come from `sessionRow` (terminal/checkoutLabel.ts).
    expect(source).toContain("sessionRow(session, repoPath, checkouts, pathOpts)");
    expect(source).toContain("groupSessionsByRepository(filteredSessions, repoPath, checkouts, pathOpts)");
    expect(source).toContain('data-testid="session-path"');
    expect(source).not.toContain("other checkout");
    // Each session is a direct child of the list. A section around the
    // repository made the group's first Go to the one a reader activated.
    const list = source.slice(
      source.indexOf('aria-label="Sessions across repositories"'),
      source.indexOf("{#if waitingForCapacity"),
    );
    expect(list).not.toContain("<section");
    expect(list).toContain('data-testid="session-group"');
    expect(source).not.toContain("session.repoPath.split(");
    expect(source).not.toMatch(/session\.repoPath\s*[!=]==\s*repoPath/);
    expect(source).toContain('data-testid="session-agent"');
  });

  it("links a resumed conversation's session back to its task, as it does an attempt's", () => {
    expect(source).toContain("{#if sessionInfo.taskRunId}");
    expect(source).toContain("openListedTask(sessionInfo.taskRunId)");
  });

  it("refits the visible session when its host is shown again", () => {
    const body = source.slice(source.indexOf("const revealedId = $derived"));
    expect(body).toContain('const revealedId = $derived(visible && mode === "shell" ? activeId : null);');
    expect(body).toContain("revealTab(id)");
    expect(body).toContain('if (!visible || mode !== "shell" || activeId !== id) return;');
  });

  it("re-runs the reveal effect only when the shown tab changes, never for the dock's props, another tab's output or a mount", () => {
    // reveal() takes focus. Before this, the effect re-ran when the dock rebuilt
    // its props object (every repository-store emission, `visible` unchanged),
    // when a background tab printed its first line (`unread`) and when any tab
    // mounted (`sessions`), each taking focus out of the session-type menu's
    // search box at a moment set by something else (harness/terminal.html
    // asserts the behaviour). It may read one derived value and nothing else.
    const start = source.indexOf("$effect(() => {", source.indexOf("const revealedId = $derived"));
    const effect = source.slice(start, source.indexOf("\n  });", start));
    const synchronous = effect.slice(0, effect.indexOf("void tick()")).replace(/^\s*\/\/.*$/gm, "");
    expect(synchronous).toContain("const id = revealedId;");
    expect(synchronous).toContain("untrack(() => {");
    const tracked = synchronous.replace(/untrack\(\(\) => \{[\s\S]*?\n    \}\);/, "");
    expect(tracked).not.toMatch(/\b(unread|sessions|browsers|visible|mode|activeId)\b/);
    expect(effect.slice(effect.indexOf("void tick()"))).toContain("revealTab(id)");
  });

  it("holds no PTY lifecycle of its own", () => {
    // The memo guard this replaces existed because an effect reading
    // $repoStore re-ran on every ~6s status poll and would have killed the
    // user's live shell per emission. There is no such effect now: a session
    // lives and dies with its own component. The dock keeps one panel per
    // visited repository tab, bound to that tab's path, so a switch cannot
    // retarget a hidden shell either.
    expect(source).not.toContain("ptyLifecycleKey");
    expect(source).not.toContain("spawnEpoch");
    expect(source).not.toContain("liveCleanupTarget");
  });

});

describe("TerminalPanel dock sections", () => {
  it("derives the pane mode from the section, so Agents and Console both take the panes off screen", () => {
    expect(source).toContain("let section = $state<DockSection>(untrack(() => {");
    // A dock saved in the old Files section opens in Shell with the Explorer showing.
    const init = source.slice(source.indexOf("let section = $state<DockSection>"), source.indexOf("const mode = $derived<PtyMode>"));
    expect(init).toContain('if (saved !== "files") return saved;');
    expect(init).toContain("terminalExplorerSidebar.setOpen(true);");
    expect(init).toContain('dockSection.set("shell");');
    expect(source).toContain('const mode = $derived<PtyMode>(section === "agents" || section === "console" ? "console" : "shell");');
    expect(source).not.toMatch(/\bmode = "(shell|console)"/);
    expect(source).toContain("dockSection.set(next);");
  });

  it("hides the strip and the pane canvas in the lenses instead of unmounting them", () => {
    expect(source).toContain('class:hidden={mode !== "shell"}');
    expect(source).not.toMatch(/\{#if (section|mode) === "shell"\}\s*<div class="terminal-strip-row/);
    expect(source).toContain("<DockAgentsSection");
    expect(source).toContain('{#if section === "agents"}');
  });

  it("keeps the explorer's open-target row to the shared control, without a second Explorer title", () => {
    const aside = source.slice(source.indexOf('data-testid="terminal-explorer-sidebar"'), source.indexOf("</aside>"));
    // The rail draws the shared "Open in" row (ExplorerOpenTarget.test.ts) and
    // the dock's buttons in its own title row: no hand-rolled bar above it.
    expect(aside).toContain('testidPrefix: "terminal-explorer"');
    expect(aside).toContain("targets: onOpenInCodeView ? DOCK_OPEN_TARGETS_WITH_CODE : DOCK_OPEN_TARGETS");
    expect(aside).toContain("{#snippet headerActions()}");
    expect(aside).not.toContain("gp-seg-btn");
    expect(aside).not.toContain('<span class="truncate">Explorer</span>');
  });

  it("opens no second file tree while the sidebar's Explorer shows the same checkout", () => {
    expect(source).toContain("const sidebarOwnsTree = $derived(");
    expect(source).toContain("$sidebarExplorerRepo as string");
    expect(source).toContain("&& !sidebarOwnsTree");
    // File panes' own rails stay closed whichever outer tree shows their
    // checkout, decided per pane so a pane in another worktree keeps its tree.
    expect(source).toContain("defaultExplorerOpen={outerTreeShows(tab.checkout) ? false : undefined}");
    expect(source).toContain("function outerTreeShows(checkout: string | null | undefined): boolean {");
    // The dock's Explorer controls go to the sidebar's tree instead.
    const toggle = source.slice(source.indexOf("function toggleExplorerSidebar()"), source.indexOf("terminalExplorerSidebar.toggle();"));
    expect(toggle).toContain("if (sidebarOwnsTree) {");
    expect(toggle).toContain("requestSidebarExplorerFocus();");
  });

  it("gives the sidebar toggle its own icon, distinct from the Files section", () => {
    const toggle = source.slice(source.indexOf('data-testid="terminal-explorer-sidebar-toggle"'), source.indexOf("</button>", source.indexOf('data-testid="terminal-explorer-sidebar-toggle"')));
    expect(toggle).toContain("<PanelLeft size={13} />");
    expect(toggle).not.toContain("FolderTree");
    expect(toggle).not.toContain("3rd split pane");
  });

  it("counts dock agent rows and unified agentAlertStore alerts on the Agents badge, wires Next alert jumping, and tells the header when the active tab is listed", () => {
    const rowsBlock = source.slice(source.indexOf("const isErrorAttention"), source.indexOf("function selectAgentRow"));
    expect(rowsBlock).toContain("agentRowsElsewhere.filter((row) => row.attention)");
    expect(rowsBlock).toContain("const agentErrorCount");
    expect(rowsBlock).toContain("const agentAttentionTone");
    expect(rowsBlock).toContain('agentErrorCount > 0 ? "danger" : agentAttention > 0 ? "warn" : null');
    const attention = source.slice(source.indexOf("const agentFailed"), source.indexOf("function selectAgentRow"));
    expect(attention).toContain("agentAlertStore.failedCount");
    expect(attention).toContain("agentAlertStore.waitingCount");
    expect(attention).toContain("agentAlertStore.total");
    expect(attention).toContain("pickNextAlert(agentAlertStore.alerts");
    expect(attention).toContain("jumpToAgentAlert(nextAlertTarget)");
    expect(attention).toContain("const activeSessionListed");
    expect(source).toContain("{agentAttentionTone}");
    expect(source).toContain("{agentErrorCount}");
    expect(source).toContain("{activeSessionListed}");
  });

  it("gives a narrow tab strip's room to the tabs and keeps the active tab in view", () => {
    const narrow = source.slice(source.indexOf("@container terminal-strip (max-width: 520px)"));
    // The Follow toggle (also in Agents) gives way unless it is on; both split buttons stay.
    expect(narrow).toMatch(/\.terminal-tab-open-split,\s*\.terminal-follow-agent:not\(\[aria-pressed="true"\]\) \{\s*display: none;/);
    expect(source).toContain('class="terminal-tab-open-split gp-icon-btn');
    expect(source).toContain('class="terminal-follow-agent gp-icon-btn');
    expect(source).not.toMatch(/terminal-split-(right|down)/);
    // Resizing the strip re-runs the reveal, which keeps clear of the scroll cue.
    const reveal = source.slice(source.indexOf("let tabStripWidth"), source.indexOf("async function splitActive"));
    expect(reveal).toContain("observeResize(scroller");
    expect(reveal).toContain("void tabStripWidth;");
    expect(reveal).toContain("TAB_STRIP_CUE_INSET_PX,");
  });

  it("lets the Explorer rail keep focus when opening it also reveals the panes", () => {
    // Agents/Console -> Explorer flips `mode` back to shell, so the pane-reveal
    // effect focuses the active pane after a tick. The rail must win.
    const explorer = source.slice(source.indexOf("let explorerFocusOwed"), source.indexOf("let selectedExplorerFile"));
    expect(explorer).toContain("if (paneRevealPending) return;");
    expect(explorer).toContain("explorerFocusOwed = true;");
    const reveal = source.slice(source.indexOf("const revealedId = $derived"), source.indexOf("// Any split sibling brought on screen"));
    expect(reveal).toContain("paneRevealPending = true;");
    // The rail takes its owed focus only after the pane has been revealed.
    expect(reveal.indexOf("settleExplorerFocus();", reveal.indexOf("revealTab(id);"))).toBeGreaterThan(reveal.indexOf("revealTab(id);"));
  });

  it("shows the tree the sidebar moved here, and opens files from that checkout", () => {
    expect(source).toContain("resolveDockRail({");
    expect(source).toContain("repoPath={dockTreeCheckout}");
    const open = source.slice(source.indexOf("function openFromExplorerSidebar("), source.indexOf("function startExplorerResize"));
    expect(open).toContain("const checkout = railTabCheckout;");
    expect(open).not.toContain("activeTab?.checkout");
    // The move is answered on mount too (the move opens the dock), and only by
    // the panel that holds that checkout.
    expect(source).toContain("isFreshExplorerRequest($dockExplorerMove)");
    expect(source).toContain("if (!holdsCheckout(move.checkout)) return;");
    expect(source).toContain("keepsRailPin({ open, activeId: active, pinnedFor: railPinnedFor })");
    // A move that mounted the panel before it had a tab is adopted by the first active tab.
    expect(source).toContain("if (railPinnedFor === null && active !== null) {");
  });

  it("opens a Files tab through the one owner every tab open uses, not a copy of its repoint search", () => {
    const open = source.slice(source.indexOf("function openFromExplorerSidebar("), source.indexOf("function startExplorerResize"));
    expect(open).toContain("openFileTabFor(filePath, line, column, { focus: true, checkout, keep, activateRepointed: false })");
    expect(open).not.toContain("canRepointFileTab(");
    // The owner keeps a double-clicked file in whichever pane it lands in, and
    // repoints a pane already on screen without moving the active pane.
    const owner = source.slice(source.indexOf("function openFileTabFor("), source.indexOf("function toggleExplorerSidebar()"));
    expect(owner).toContain("const activateRepointed = options?.activateRepointed ?? shouldFocus;");
    expect(owner).toContain("tabState = activateRepointed ? activateTab(updated, visibleFile.id) : updated;");
    expect(owner).toContain("if (options?.keep) keepFileShown(filePath, checkout, visibleFile.id);");
    expect(owner).toContain("if (options?.keep && filePath) keepFileShown(filePath, checkout, opened.id);");
  });

  it("publishes the checkout its visible rail shows, so the Explorer page yields to it", () => {
    expect(source).toContain('setDockExplorerShown(railPanel, visible && explorerSidebarOpen && mode === "shell" ? dockTreeCheckout : null);');
    expect(source).toContain("onDestroy(() => setDockExplorerShown(railPanel, null));");
  });

  it("tells the Console apart from Shell where a reader first meets it", () => {
    expect(source).toContain('data-testid="console-vs-shell"');
    expect(source).toContain('data-testid="console-open-shell" onclick={() => setSection("shell")}');
  });

  it("treats Explorer as a toggle beside Shell, never a section the dock sits in", () => {
    // The chord and the header's Explorer control both arrive as "files".
    const set = source.slice(source.indexOf("function setSection(next: DockSection)"), source.indexOf("function showShell()"));
    expect(set).toContain('if (next === "files") {');
    expect(set).toContain("showExplorer();");
    const show = source.slice(source.indexOf("function showExplorer()"), source.indexOf("let selectedExplorerFile"));
    // From a lens it brings Shell forward; in Shell it shows or hides the tree.
    expect(show).toContain('const fromLens = section === "agents" || section === "console";');
    expect(show).toContain('if (fromLens) setSection("shell");');
    expect(show).toContain("terminalExplorerSidebar.setOpen(false);");
    expect(show).toContain("terminalExplorerSidebar.setOpen(true);");
    // One tree per checkout: the sidebar's wins.
    expect(show.indexOf("requestSidebarExplorerFocus();")).toBeLessThan(show.indexOf("setOpen(true)"));
    // The rail is the saved choice only; no section peeks at it.
    expect(source).toContain("const explorerSidebarOpen = $derived(Boolean(repoPath) && explorerPreferenceOpen && !sidebarOwnsTree);");
    expect(source).not.toContain('section === "files")');
    // Pressed while this checkout's tree is on screen anywhere, the sidebar included.
    expect(source).toContain('const explorerShown = $derived((explorerSidebarOpen && mode === "shell") || sidebarOwnsTree);');
    expect(source).toContain("explorerOpen={explorerShown}");
  });

  it("takes the section chords before the tab and split chords, from the panel and from xterm", () => {
    const sectionChord = source.slice(source.indexOf("function handleSectionChord"), source.indexOf("function handleChord"));
    expect(sectionChord).toContain("dockSectionForChord(event, $hostPlatform.os)");
    expect(sectionChord).toContain("event.preventDefault();");
    // xterm asks `onChord` (handleChord) before it sends a key to the PTY, so
    // the section chord must be answered there or a focused shell receives it.
    const chords = source.slice(source.indexOf("function handleChord"));
    expect(chords.indexOf("handleSectionChord(event)")).toBeGreaterThan(-1);
    expect(chords.indexOf("handleSectionChord(event)")).toBeLessThan(chords.indexOf('if (mode !== "shell") return false;'));
    const keys = source.slice(source.indexOf("function handlePanelKey"));
    expect(keys.indexOf("handleSectionChord(event)")).toBeLessThan(keys.indexOf("handleChord(event)"));
    expect(source).toContain("onChord={handleChord}");
  });

  it("moves the pair switcher and split indicator into the strip row, and the strip's session search and tab options into the dock menu", () => {
    const strip = source.slice(source.indexOf('class="terminal-strip-row'), source.indexOf("Only the tabs scroll"));
    expect(strip).toContain('data-testid="terminal-pair-switcher"');
    expect(strip).toContain('data-testid="terminal-header-split-indicator"');
    expect(strip).toContain('data-testid="terminal-hidden-split-alert"');
    expect(source).not.toContain('aria-label="Find terminal session" aria-expanded');
    expect(source).not.toContain('aria-label="Terminal tab options"');
    expect(headerSource).toContain('data-testid="dock-menu-find-session"');
    expect(headerSource).toContain('data-testid="dock-menu-tab-options"');
  });
});

describe("TerminalPanel rendering", () => {
  it("renders the header with the section switcher", () => {
    const { body } = render(TerminalPanel);
    expect(body).toContain('aria-label="Dock"');
    expect(body).toContain("Shell");
    expect(body).toContain("Agents");
    expect(body).toContain("Explorer");
    expect(body).toContain("Console");
  });

  it("labels the session count as open sessions against the limit", () => {
    // The count lives in the header's ⋯ menu now, so the menu is rendered open.
    const { body } = render(DockHeader, {
      props: { ...headerProps, sessionCountLabel: sessionCountLabel(3, 32), menuOpen: true },
    });
    const match = body.match(/data-testid="terminal-session-count"[^>]*>([\s\S]*?)<\/button>/);
    expect(match).not.toBeNull();
    const text = stripMarkupTags(match?.[1] ?? "").replace(/\s+/g, " ").trim();
    // The old control was an unlabeled `0/32` icon button.
    expect(text).toMatch(/^All sessions \d+ open \/ \d+ limit$/);
    expect(text).not.toBe("0/32");
    expect(headerSource).toContain('aria-controls={sessionListOpen ? "terminal-session-list" : undefined}');
    expect(source).toContain('data-testid="session-group"');
    expect(source).toContain("sessionListNotice");
    expect(source).not.toContain('aria-label="Terminal shortcuts"');
    expect(source).not.toContain("{$terminalSessions.length}/{$terminalSessionLimit}");
  });
});

describe("TerminalPanel tab strip", () => {
  // Rendered in harness/terminal.html: the new-tab chord opens a second tab;
  // a new shell tab starts in the directory of the shell beside it; session
  // search filters and activates; the strip scrolls and compresses when
  // crowded and scrolls a new tab into view; the global limit disables New
  // and names itself, and raising it frees a place at once; close kills only
  // its own session; the Console switch preserves sessions; the four chrome
  // popovers sit above the grid and the launcher menu overlays it without
  // shifting it. What stays is what the fixture does not reach.
  it("never restarts the one session to change launcher", () => {
    expect(source).not.toContain("selectLauncher");
  });
  it("says the strip itself is full apart from the session limit", () => {
    // The fixture's session limit is reached long before the strip's bound.
    expect(source).toContain("const stripFull = $derived(!canOpenTab(tabState, MAX_STRIP_TABS))");
    expect(source).toContain("already holds {MAX_STRIP_TABS} tabs");
  });
  it("consumes a queued request only once its tab holds a session slot", () => {
    // Consumed when the tab opened, a request lost the race for the last
    // slots and was never retried. It stays queued until admitted, and a
    // refusal drops the tab and leaves the request waiting.
    expect(source).toContain("onAdmitted={() => admitTab(tab.id)}");
    expect(source).toContain("onRefused={() => refuseTab(tab.id)}");
    const opener = source.slice(source.indexOf("const admitting = new Set"), source.indexOf("function admitTab"));
    expect(opener).toContain("admitting.add(opened.id)");
    expect(opener.match(/consumeTaskTerminalRequest\(/g)).toHaveLength(1);
    // The refusal unmarks the tab only by dropping it, so the tab is never on
    // the strip unmarked, and it keeps the request for the next free slot.
    const refuse = source.slice(source.indexOf("function refuseTab"), source.indexOf("function refuseTab") + 600);
    expect(refuse).toContain("dropTab(id, true)");
    expect(refuse).not.toContain("admitting.delete(id)");
    // A tab closed by hand before it took a slot must give its room back, or
    // every such close shrinks this panel's room for queued starts for good.
    const drop = source.slice(source.indexOf("function dropTab"), source.indexOf("function handleChord"));
    expect(drop).toContain("admitting.delete(id)");
    expect(drop).toContain("if (keepRequest) releaseTaskTerminal(holder, request);");
    expect(drop).toContain("else consumeTaskTerminalRequest(request);");
  });

  it("routes chords through the shared parser rather than inline key tests", () => {
    expect(source).toContain("terminalTabChord(event)");
    expect(source).toContain("onChord={handleChord}");
  });

  it("drops the session handle when its tab closes", () => {
    // Leaving it in the record keeps a disposed component reachable and lets
    // the reveal effect call into it.
    const body = source.slice(source.indexOf("function dropTab"));
    expect(body).toContain("const { [id]: _gone, ...rest } = sessions;");
  });

  it("has a single mount that focuses the command input", () => {
    expect(source.match(/onMount\(/g)?.length).toBe(1);
    expect(source).toContain("inputEl?.focus()");
  });

  it("cancels the pending copy-feedback timer on teardown", () => {
    // The handle is captured so a fast unmount cannot fire the reset into a
    // dead component; rapid copies replace the timer instead of stacking.
    expect(source).toContain("let copiedResetTimer: ReturnType<typeof setTimeout> | null = null;");
    // Two clears total: one in copyOutput (replacing a pending reset), one in cleanup.
    expect(source.match(/clearTimeout\(copiedResetTimer\)/g)?.length).toBe(2);
    const start = source.indexOf("return () => {", source.indexOf("onMount("));
    expect(source.indexOf("clearTimeout(copiedResetTimer)", start)).toBeGreaterThan(start);
  });
});


describe("TerminalPanel agent-session record", () => {
  const claim = source.slice(
    source.indexOf("const claimed = terminalLaunchRequests.take("),
    source.indexOf("claimed.complete(opened ? undefined : capacityTitle);"),
  );

  it("remembers a prompt launch for every PROMPT_LAUNCHERS value, Grok and Antigravity included", () => {
    // `AgentTerminal.launcher` is `PromptLauncher`; a handwritten
    // `claude || codex` filter dropped the session row Coverage and Health
    // use to reveal a Grok or Antigravity run that did spawn.
    expect(claim).toContain("isPromptLauncher(claimed.launcher)");
    expect(claim).not.toMatch(/claimed\.launcher === "(claude|codex|grok|agy)"/);
    expect(claim).toContain("claimed.prompt !== undefined");
    expect(source).toMatch(/import \{[^}]*\bisPromptLauncher\b[^}]*\} from "\.\.\/terminal\/launchRequests"/);
  });
});

describe("TerminalPanel session failures are visible in Shell mode", () => {
  function body(name: string): string {
    const start = source.indexOf(`async function ${name}(`);
    expect(start).toBeGreaterThan(-1);
    const next = source.indexOf("\n  }\n", start);
    return source.slice(start, next);
  }

  it("renders the session error panel-level, ahead of the Console block", () => {
    // The old field was only drawn inside `{#if mode === "console"}`, so a
    // failed Go to / Close in Shell mode showed nothing at all.
    const strip = source.indexOf('data-testid="terminal-session-error"');
    expect(strip).toBeGreaterThan(-1);
    expect(strip).toBeLessThan(source.indexOf('{#if section === "console"}'));
    expect(source).toContain('role="alert"');
    expect(source).toContain('aria-label="Dismiss"');
  });

  it("writes session failures to sessionError, never to the Console's validationError", () => {
    for (const name of ["openListedTask", "goToSession", "closeListed", "requestClose"]) {
      const text = body(name);
      expect(text, name).toContain("sessionError =");
      expect(text, name).not.toContain("validationError =");
    }
  });

  it("offers the Claude + Antigravity pair split preset and passes snippet split support to TerminalSession", () => {
    expect(source).toContain("function openPairSplit()");
    expect(source).toContain('data-testid="terminal-pair-split-preset"');
    expect(source).toContain("onOpenSnippetSplit=");
  });

  it("subscribes to scoped child terminal spawns and agent open-file split requests scoped by repository identity", () => {
    expect(source).toContain("agentEvents.subscribePanelEvents({");
    expect(source).toContain("unsubAgentPanel();");
    expect(source).toContain("function handleChildSpawned(payload: TerminalChildSpawnedPayload)");
    expect(source).toContain("openAttachedChildTab(tabState, {");
    expect(source).toContain("function handleAgentOpenFile(payload: TerminalOpenFileRequestPayload)");
    expect(source).toContain("sameRepo(payload.repo_path, repoPath, pathOpts)");
  });

  it("gates cold-boot split hydration on detached session adoption, keeps split panes at their minimum height by scrolling, formats drops for recipient launcher, and guards 8-pane tab drops", () => {
    expect(source).toContain("detachedAdoptionSettled");
    expect(source).toContain("serializeSplitWorkspace(");
    // Panes are fractions of a canvas at least `minimumSplitHeight` tall, so a
    // short dock scrolls instead of crushing a split's grids to no rows; a
    // split pane's own min-height is never zeroed again.
    expect(source).toContain("minimumSplitHeight(splitRoot, activeId, zoomedPaneId)");
    expect(source).toContain("style:min-height={`${paneCanvasMinHeight}px`}");
    expect(source).not.toContain('.terminal-pane { min-height: 0; }');
    expect(source).toContain("function sendPathsToPreferredSession(paths: readonly string[])");
    expect(source).toContain("repoPath={tab.checkout ?? repoPath}");
    expect(source).toContain("fallbackPath={tab.fallbackPath}");
    expect(source).toContain("!hasPane(splitRoot, draggedTabId) && leafPaneIds(splitRoot).length >= MAX_SPLIT_PANES");
  });

  it("exposes Follow Agent toggle, live-reveals or refreshes touched files and plan artifacts, and wires onSendToAgent to TerminalSession", () => {
    expect(source).toContain('data-testid="terminal-follow-agent-toggle"');
    expect(source).toContain("onTouchedFile: handleAgentTouchedFile");
    expect(source).toContain("function handleAgentTouchedFile(payload: TerminalAgentTouchedFilePayload)");
    expect(source).toContain("reloadIfClean()");
    expect(source).toContain("onSendToAgent={sendReferenceToAgent}");
  });

  it("lets Follow Agent drive only the one pane it owns, and end when the user closes or takes it", () => {
    // The decision lives in terminal/followAgent.ts (behaviour-tested there);
    // these pin that the panel routes every touched file through it. Follow
    // used to retarget whichever file pane was visible — the user's own — and
    // open a fresh split per edit once that pane was closed.
    const handler = source.slice(
      source.indexOf("function handleAgentTouchedFile("),
      source.indexOf("function handleFileDropOnPane("),
    );
    expect(handler).toContain("decideFollow(followTarget, tabState.tabs, followPaneFile)");
    expect(handler).toContain('decision.kind === "stop"');
    expect(handler).not.toContain("existingVisibleFile");
    expect(handler).toContain("reuseSameFileOnly: true");
    expect(handler).toContain("if (!before.has(shown.id)) adoptFollowPaneById(shown.id);");
    expect(source).toContain("followPaneOpen(target, tabs)");
    // Every way follow turns on goes through startFollowing, which records the pane it owns.
    expect(source.match(/followAgent = true;/g)).toHaveLength(1);
    expect(source).toContain("startFollowing(fileId);");
    expect(source).toContain("onclick={() => { if (followAgent) stopFollowing(); else startFollowing(); }}");
  });

  it("wires parent-child supervision (↳ badge, Stop children, onChildClosed) and offers no pane-to-pane handoff button", () => {
    expect(source).toContain("onChildClosed: handleChildClosed");
    expect(source).toContain("function handleChildClosed(payload: TerminalChildClosedPayload)");
    expect(source).toContain('data-testid="terminal-tab-child-badge"');
    expect(source).toContain('data-testid="terminal-stop-children-btn"');
    // The header's "Hand off → <agent>" buttons were removed: they pasted a screen tail
    // into the peer pane and spent header width per peer. Context goes through the
    // recipient / context tray, and work transfer through the A2A handoff.
    expect(source).not.toContain("terminal-pair-handoff-btn");
    expect(source).not.toContain("PairHandoff");
    // Split peers instead: the panel publishes its split groups so the agents in them reach each
    // other over the A2A bus, and the group chip (not the header) says how many it links.
    expect(source).toContain("createSplitPublisher({");
    expect(source).toContain("splitPublishPayload(splitGroups, backendSessionIdByTabId)");
    expect(source).toContain('data-testid="terminal-group-agent-link"');
    expect(source).toContain('data-testid="terminal-tab-ctx-message-agent"');
    expect(source).toContain("messageSplitAgent({ repoPath: path, peerId, body: body.trim() })");
  });

  it("offers all four Workspace Split Presets and delegates isolated worktree provisioning to the dock host", () => {
    expect(source).toContain('data-testid="terminal-preset-agent-diff"');
    expect(source).toContain('data-testid="terminal-pair-split-preset"');
    expect(source).toContain('data-testid="terminal-preset-fullstack"');
    expect(source).toContain('data-testid="terminal-preset-worktree-agent"');
    expect(source).toContain("onCreateAgentWorktree");
    expect(source).not.toContain('"cmd_add_worktree"');
    expect(source).toContain("openCheckoutTab(");
  });

  it("renders the durable session ledger Reopen N agents banner with shell, corrupt, and per-row error handling (S2-03 & S2-05)", () => {
    expect(source).toContain("subscribeSessionLedger()");
    expect(source).toContain('data-testid="terminal-session-ledger-banner"');
    expect(source).toContain("reopenBannerHeading(repoReopenableOffers.length)");
    expect(source).toContain('data-testid="terminal-ledger-not-restorable"');
    expect(source).toContain('data-testid="terminal-ledger-unreadable"');
    expect(source).toContain('data-testid="terminal-ledger-row-error"');
    expect(source).toContain("reopenSessionLedgerOffer(");
    expect(source).toContain("reopenAllSessionLedgerOffers(");
    expect(source).toContain("dismissSessionLedgerRow(");
  });

  it("reports open dock tab counts to panelTabCounts and offers all sessionTypes in the empty state", () => {
    expect(source).toContain("panelTabCounts.report(");
    expect(source).toContain("panelTabCounts.forget(");
    const emptyStart = source.indexOf('{:else if tabState.tabs.length === 0}');
    const emptyEnd = source.indexOf('tabState.tabs as tab', emptyStart);
    expect(emptyStart).toBeGreaterThan(-1);
    expect(emptyEnd).toBeGreaterThan(emptyStart);
    const emptyState = source.slice(emptyStart, emptyEnd);
    expect(emptyState).toContain("{#each sessionTypes as launcher (launcher.kind)}");
    expect(emptyState).toContain("data-testid={`terminal-empty-launch-${launcher.kind}`}");
    expect(emptyState).toContain("canCreateKind(launcher.kind)");
    expect(emptyState).not.toContain("openBrowserFor(");
    expect(emptyState).toContain("newTab(launcher.kind)");
  });

  it("surfaces the active session summary, 3-tier split tab strip markers, constant-height split pane headers, and live session retitling", () => {
    expect(headerSource).toContain('data-testid="terminal-active-session-summary"');
    expect(source).toContain('data-testid="terminal-header-split-indicator"');
    expect(source).toContain('data-active={isActiveTab ? "true" : "false"}');
    expect(source).toContain('data-in-split={inVisibleSplit ? "true" : "false"}');
    expect(source).toContain('data-testid="terminal-tab-split-slot"');
    expect(source).toContain('data-testid="terminal-split-pane-header"');
    expect(source).toContain('data-testid="terminal-split-active-badge"');
    expect(source).toContain("removePaneFromSplit(");
    expect(source).toContain("zoomSplitPane(");
    expect(source).toContain("effectiveSessionTitle(tab, effectiveAgentStatuses[tab.id])");
    // Constant-height header inside split panes with tonal step only (never border-b hairline) and no destructive Close Browser aria-label collision.
    expect(source).toContain("h-7 shrink-0");
    expect(source).toContain("aria-label={`Remove ${tabLabel(tab)} from split`}");
  });

  it("wires zoomed hidden-sibling alerts, center swap drops, split-pane pinning, Open in split, container-query narrow headers, inline rename, and cross-surface slot markers", () => {
    // P0.2: zoomed hidden sibling attention alert + visibleIds unread clearing
    expect(source).toContain("summarizeHiddenSplitSiblings(");
    expect(source).toContain('data-testid="terminal-hidden-split-alert"');
    expect(source).toContain('data-testid="terminal-zoomed-hidden-alert"');
    expect(source).toContain("revealHiddenSplitUrgent()");

    // P0.3: durable ledger row title display
    expect(source).toContain('data-testid="terminal-ledger-row-title"');

    // P1.5: center swap drop zone + draggable split-pane header
    expect(source).toContain("swapPanes(splitRoot,");
    expect(source).toContain('data-testid="terminal-tab-drop-swap"');

    // P1.6: split-pane pinning + 1-click Open in split
    expect(source).toContain("chooseSplitReplacementSlot(");
    expect(source).toContain('data-testid="terminal-split-pin-btn"');
    expect(source).toContain('data-testid="terminal-tab-pin-toggle"');
    expect(source).toContain('data-testid="terminal-tab-open-in-split"');

    // P1.8: @container split-pane narrow header responsiveness + inline rename + Console active summary return
    expect(source).toContain("@container split-pane");
    expect(source).toContain('data-testid="terminal-inline-rename-input"');
    expect(headerSource).toContain("→ Shell");

    // P2.9: Sessions across repositories Active & Split #slot badges
    expect(source).toContain('data-testid="session-split-slot"');
    expect(source).toContain('data-testid="session-active-badge"');
    expect(source).toContain('data-testid="session-attention-badge"');

    // Native hook attention fallback (`$sessionActivity`), 8-pinned-pane activeId preservation,
    // non-child reclaimed title hydration without launchName pollution, and inline rename focus restore
    expect(source).toContain("activityToAgentStatus(");
    expect(source).toContain("activityAttentionLabel($sessionActivity");
    expect(source).toContain('choice?.mode === "blocked"');
    expect(source).toContain("all 8 split panes are pinned");
    expect(source).toContain("title: meta.parentSessionId ? (reclaimed.title ?? null) : null");
    expect(source).toContain("restoreFocusAfterInlineRename(");
  });

  it("supports multiple grouped terminal pairs with pair capsules, header switcher, pair presets, and non-destructive switching", () => {
    expect(source).toContain('data-testid="terminal-tab-group"');
    expect(source).toContain('data-testid="terminal-tab-group-badge"');
    expect(source).toContain('data-testid="terminal-tab-group-unsplit"');
    expect(source).toContain('data-testid="terminal-pair-switcher"');
    expect(source).toContain('data-testid="terminal-pair-switcher-btn"');
    expect(source).toContain('data-testid="terminal-group-rename-input"');
    expect(source).toContain('data-testid="terminal-preset-shell-pair"');
    expect(source).toContain('data-testid="terminal-preset-agent-shell-pair"');
    expect(source).toContain("upsertSplitGroup(");
    expect(source).toContain("coLocateTabsForGroups(");
    expect(source).toContain("summarizeSplitGroupAttention(");
  });

  it("docks a non-splitting File Explorer sidebar with user-controlled open targets, exposes File Explorer + icons in Session Typer, and supports predictable tab drag-and-drop + tab context menu", () => {
    // 1. Docked File Explorer sidebar (never forces a 3rd split pane on toggle) + user-controlled Tab | Split | Code target
    expect(source).toContain('data-testid="terminal-explorer-sidebar-toggle"');
    expect(source).toContain('data-testid="terminal-explorer-sidebar"');
    // Tab | Split | Code | Auto, through the shared control.
    expect(source).toContain('testidPrefix: "terminal-explorer"');
    expect(source).toContain('const DOCK_OPEN_TARGETS_WITH_CODE = ["auto", "tab", "split", "code"]');
    // The same resolver and the same stored setting as the sidebar's explorer.
    expect(source).toContain("resolveFileOpen(");
    expect(source).toContain("$sidebarNavStore.openTarget");
    expect(source).not.toContain("resolveExplorerFileAction(");
    expect(source).not.toContain("terminalExplorerSidebar.setTarget");
    expect(source).not.toContain("function toggleFilePaneSplit()");

    // 2. Session Typer includes File Explorer via dockTabTypesFor + renders LauncherIcon on trigger and presets
    expect(source).toContain("dockTabTypesFor(");
    expect(source).toContain("offeredDockTabKind(");
    expect(source).toContain('data-testid="terminal-launcher-toggle-explorer"');
    expect(source).toContain('data-testid="terminal-empty-launch-file"');
    const launcherTrigger = source.slice(
      source.indexOf("data-terminal-launcher"),
      source.indexOf("data-terminal-new"),
    );
    expect(launcherTrigger).toContain("<LauncherIcon kind={nextLauncher}");

    // 3. Predictable tab-strip drag-and-drop (before/after drop bars, detach dropzone, group reorder) + right-click context menu
    expect(source).toContain("classifyTabStripDropZone(");
    expect(source).toContain("applyTabStripDrop(");
    expect(source).toContain("detachTabToStripEnd(");
    expect(source).toContain("reorderSplitGroupInStrip(");
    expect(source).toContain("moveSplitGroupToStripEnd(");
    expect(source).toContain('data-testid="terminal-tab-drop-before"');
    expect(source).toContain('data-testid="terminal-tab-drop-after"');
    expect(source).toContain('data-testid="terminal-tab-detach-dropzone"');
    expect(source).toContain('data-testid="terminal-tab-split-dropzone"');
    expect(source).toContain('data-testid="terminal-tab-context-menu"');
    expect(source).toContain("dockFileTabToSidebar(");
    expect(source).toContain('"Switch to tab"');
    expect(source).toContain('"Split left"');
    expect(source).toContain('"Split right"');
    expect(source).toContain('aria-hidden="true" data-testid="terminal-tab-split-slot"');
    expect(source).not.toContain("if (!meta.filePath) continue;");

    // 4. Clicking + (openBeside) opens a standalone Browser tab via newTab rather than forcing a 2-pane split
    const openBesideBody = source.slice(
      source.indexOf("async function openBeside("),
      source.indexOf("async function closeListed("),
    );
    expect(openBesideBody).not.toContain("openBrowserFor(");
    expect(openBesideBody).toContain("newTab(launcher)");

    // 5. Cold-boot file split preserves an anchor shell, folder drops on file panes forward to session, and ledger rows suppress generic startup titles
    const initialTabsBody = source.slice(
      source.indexOf("function requestWillOpenFirstTab(): boolean"),
      source.indexOf("function initialTabs(): TabState"),
    );
    expect(initialTabsBody).toContain('launch.launcher === "file"');
    expect(initialTabsBody).toContain('launch.fileOpenMode !== "tab"');
    const fileDropBody = source.slice(
      source.indexOf("function handleFileDropOnPane("),
      source.indexOf("function canEdgeSplitDrop("),
    );
    expect(fileDropBody).toContain("filesOnly");
    const ledgerRowBlock = source.slice(
      source.indexOf('data-testid="terminal-ledger-row"'),
      source.indexOf('data-testid="terminal-ledger-reopen-btn"'),
    );
    expect(ledgerRowBlock).toContain("isGenericLauncherTitle(");
  });

  it("exposes right-click context menus for tabs, split panes, pair badges, and split toolbar controls", () => {
    // 1. Portaled tab, split toolbar, and pair group menus exist with keyboard/accessibility triggers
    expect(source).toContain('data-testid="terminal-tab-context-menu"');
    expect(source).toContain('data-testid="terminal-split-context-menu"');
    expect(source).toContain('data-testid="terminal-group-context-menu"');
    expect(source).toContain("resolveContextMenuPoint(");
    expect(source).toContain('event.key === "ContextMenu"');

    // 2. Split toolbar context menu supports explicit placement (right/left/down/up), session creation, and pairing
    expect(source).toContain('data-testid="terminal-split-ctx-place-right"');
    expect(source).toContain('data-testid="terminal-split-ctx-place-left"');
    expect(source).toContain('data-testid="terminal-split-ctx-place-down"');
    expect(source).toContain('data-testid="terminal-split-ctx-place-up"');
    expect(source).toContain("splitPaneWithNewKind(");
    expect(source).toContain('data-testid="terminal-split-ctx-pair-tab"');

    // 3. Layout & pair controls wire into flipSplitOrientation, swapWithAdjacentSplitPane, moveSplitGroupByStep, equalize, and ungroup
    expect(source).toContain("flipSplitOrientation(");
    expect(source).toContain("swapWithAdjacentSplitPane(");
    expect(source).toContain("moveSplitGroupByStep(");
    expect(source).toContain("equalizeGroupSplits(");
    expect(source).toContain("ungroupAllPairs(");

    // 4. Upgraded tab context menu exposes directional split controls, new-session splits, and bulk close actions
    expect(source).toContain('data-testid="terminal-tab-ctx-split-left"');
    expect(source).toContain('data-testid="terminal-tab-ctx-split-up"');
    expect(source).toContain('data-testid="terminal-tab-ctx-split-new-right"');
    expect(source).toContain("closeOtherTabs(");
    expect(source).toContain("closeTabsToRight(");
    expect(source).toContain("closeEndedTabs(");
  });

  it("wires rich output copy actions, Select-to-Copy toggle, initialCommand, and run-in-new-split-shell handoff", () => {
    expect(source).toContain("setTabInitialCommand(");
    expect(source).toContain("async function runCommandInNewSplitShell(");
    expect(source).toContain('value="copy-md"');
    expect(source).toContain('value="last-cmd"');
    expect(source).toContain('value="run-last-new-shell"');
    expect(source).toContain('data-testid="terminal-tab-opt-copy-on-select"');
    expect(source).toContain("initialCommand={tab.initialCommand}");
    expect(source).toContain("onRunInNewShell={(cmd, sub) => void runCommandInNewSplitShell(tab.id, cmd, sub)}");
  });
});

describe("TerminalPanel reload restore wiring", () => {
  // The restore decisions are pure (reloadRestore.test.ts); these pin that the
  // effects stay thin callers and run in the order the design needs.
  it("restores the saved strip before the split hydration, which remaps through it", () => {
    const restore = source.indexOf("if (!stripRestorePending) return;");
    const hydrate = source.indexOf("stripRestorePending || hydratedSplitForRepo === key");
    expect(restore).toBeGreaterThan(-1);
    expect(hydrate).toBeGreaterThan(restore);
    expect(source).toContain("if (restoredIdMap) for (const [oldId, newId] of restoredIdMap) paneIdMap.set(oldId, newId);");
    expect(source).toContain("planReloadRestore({");
    expect(source).toContain("composeWorkspaceWithStrip(");
  });
  it("starts empty, not with a fresh shell, while a saved strip awaits the host's session list", () => {
    const body = source.slice(source.indexOf("function initialTabs(): TabState"), source.indexOf("let tabState = $state<TabState>"));
    expect(body).toContain("if (stripRestorePending) return { tabs: [], activeId: null };");
  });
  it("waits for the settled listing, never the timeout, before restoring", () => {
    const effect = source.slice(source.indexOf("if (!stripRestorePending) return;"), source.indexOf("planReloadRestore({"));
    expect(effect).toContain("restoreStep({");
    expect(effect).not.toContain("|| adoptionTimedOut");
    expect(effect.indexOf("if (step === \"wait\") return;")).toBeLessThan(effect.indexOf("stripRestorePending = false"));
  });
  it("closing a not-yet-shown restored tab asks as for a running agent and kills its session", () => {
    expect(source).toContain('deferredTabs.has(id),');
    const body = source.slice(source.indexOf("async function requestClose("), source.indexOf("/** Whether closing this tab may go ahead"));
    expect(body).toContain("if (deferredTabs.has(id))");
    expect(body).toContain("await adoptedRecordFor(id)?.close(origin);");
    expect(body.indexOf("await confirmClose(id)")).toBeLessThan(body.indexOf("adoptedRecordFor(id)?.close(origin)"));
  });
  it("mounts a restored background tab's session only when it is first shown", () => {
    expect(source).toContain("{:else if !deferredTabs.has(tab.id)}");
    expect(source).toContain("if (attach) reclaimAdoptedSession(attach);");
  });
  it("warms through the ledger, only into a laid-out panes area, and lays the pane out until the session starts", () => {
    const at = source.indexOf("const prewarm = createPrewarmLedger(undefined, pageWarmCount);");
    const effect = source.slice(at, at + 3200);
    expect(effect).toContain("prewarm.plan({");
    // The bound is the page's, and what this host may warm now comes from its profile and pressure.
    expect(effect).toContain("prewarmTabLimit($resourceProfile, $hostPressure)");
    expect(effect).toContain("max: prewarmLimit,");
    expect(source).toContain("warming={warming.has(tab.id)}");
    expect(effect).toContain("prewarm.begin(next, performance.now()");
    expect(effect).toContain("hasRenderedBox(panesContainerEl)");
    expect(effect).toContain("!visible || mode !== \"shell\"");
    expect(effect).toContain("prewarm.settle(");
    expect(source).toContain("class:hidden={!isVisiblePane && !warming.has(tab.id)}");
    expect(source).toContain("class:invisible={!isVisiblePane && warming.has(tab.id)}");
    expect(source).toContain("inert={!isVisiblePane && warming.has(tab.id)}");
    // The first-show path and the warm-up share one takeover.
    expect(source).toContain("untrack(() => takeOverDeferred(due));");
  });
  it("preserves checkout in applyPersistedLeafMeta, peeks before reclaiming split leaves, and blocks launcher fallback for session leaves", () => {
    const applyFn = source.slice(
      source.indexOf("function applyPersistedLeafMeta("),
      source.indexOf("let hydratedSplitForRepo"),
    );
    expect(applyFn).toContain("if (meta.checkout)");
    expect(applyFn).toContain("checkout: meta.checkout");

    expect(source).toContain("allowBrowser: $hostPlatform.browser_sessions,");

    const hydrateEffect = source.slice(
      source.indexOf("stripRestorePending || hydratedSplitForRepo === key"),
      source.indexOf("let lastPersistedSplitKey"),
    );
    const peekIdx = hydrateEffect.indexOf("const candidate = peekAdoptedSession(meta.backendSessionId);");
    const reclaimIdx = hydrateEffect.indexOf("const reclaimed = reclaimAdoptedSession(meta.backendSessionId);");
    expect(peekIdx).toBeGreaterThan(-1);
    expect(reclaimIdx).toBeGreaterThan(peekIdx);
    expect(hydrateEffect).toContain("sameRepo(candidate!.repoPath, meta.checkout, pathOpts)");
    expect(hydrateEffect).toContain("if (meta.backendSessionId) continue;");
    expect(hydrateEffect).not.toContain("if (restoredIdMap && meta.backendSessionId) continue;");
  });
});

describe("TerminalPanel names the route of every close", () => {
  // The panel's closes run in the Svelte component, which vitest does not
  // mount; harness/terminal.html asserts the origin each route sends at run time.
  it("sends tab_close for a single tab, batch_close for the batch routes", () => {
    expect(source).toContain('async function requestClose(id: string, origin: KillOrigin = "tab_close")');
    expect(source).toContain('await requestClose(id, "batch_close");');
    expect(source).toContain('?.close(origin)');
  });
  it("sends stop_children from Stop children and sessions_list_stop from the Sessions list", () => {
    expect(source).toContain('sessions[child.id]?.close("stop_children")');
    expect(source).toContain('closeWithConfirmation(session, "sessions_list_stop")');
  });
});

describe("TerminalPanel reads a failed listing as failed, not empty", () => {
  it("hands the failed latch to restoreStep, and the bridge retries the listing", () => {
    const effect = source.slice(source.indexOf("if (!stripRestorePending) return;"), source.indexOf("A restored background tab takes its session over"));
    expect(effect).toContain("const failed = $detachedAdoptionFailed;");
    expect(effect).toMatch(/settled,\s+failed,\s+timedOut,/);
    const bridge = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "SessionNotificationBridge.svelte"), "utf8");
    expect(bridge).toContain("retryListing(() => adoptDetachedSessions(");
  });
});

describe("TerminalPanel cross-repo and folderMode split wiring", () => {
  it("threads folderMode through openFileSplitFor, selectInFilePane, and TerminalFilePane, and routes external Code-view opens via prop", () => {
    const splitFn = source.slice(
      source.indexOf("function openFileSplitFor("),
      source.indexOf("function tabIdForBackendSession("),
    );
    expect(splitFn).toContain("folderMode?: boolean;");
    expect(splitFn).toContain("const folderMode = Boolean(options?.folderMode);");
    expect(splitFn).toContain("cleanCheckout,\n          folderMode,");
    expect(splitFn).toContain("{ checkout: cleanCheckout, fallbackPath: options?.fallbackPath, folderMode }");

    const selectFn = source.slice(
      source.indexOf("function selectInFilePane("),
      source.indexOf("function openFromExplorerSidebar("),
    );
    expect(selectFn).toContain("const folderMode = Boolean(current.folderMode);");
    expect(selectFn).toContain("fileTabFor(tabState, filePath, current.checkout, folderMode)");

    expect(source).toContain("folderMode={Boolean(tab.folderMode)}");
    expect(source).toContain("onOpenExternalInCodeView?: (");
    expect(source).toContain("tab.folderMode || (tab.checkout && repoPath && !sameRepo(tab.checkout, repoPath, pathOpts))");
    expect(source).toContain("onOpenExternalInCodeView(tab.checkout ?? repoPath ?? \"\", fp, line, Boolean(tab.folderMode))");
  });

  it("wires 5-arg onOpenFileSplit, onRevealDirectory, and docked ExplorerRail revealRequest to TerminalSession", () => {
    expect(source).toContain('import { requestTreeReveal, treeRevealRequest } from "../files/revealRequests";');
    expect(source).toContain("revealRequest={$treeRevealRequest}");
    expect(source).toContain("onOpenFileSplit={(path, line, column, fallbackPath, extra) =>");
    expect(source).toContain("checkout: extra?.checkout ?? tab.checkout,");
    expect(source).toContain("folderMode: extra?.folderMode ?? false,");
    expect(source).toContain("onRevealDirectory={(dirPath) => {");
    expect(source).toContain("if (!explorerSidebarOpen) terminalExplorerSidebar.setOpen(true);");
    expect(source).toContain("if (dirPath) requestTreeReveal(dirPath);");
  });
});

describe("gate posture on the tab strip (spec 004 T-05)", () => {
  it("labels a tab from the shared posture helper, not a launcher list of its own", () => {
    // The posture helpers come from the shared module (whose import list has
    // grown since), never from a list declared in the panel.
    const dockAgentsImport = source.match(/import \{([^}]*)\} from "\.\.\/terminal\/dockAgents";/)?.[1] ?? "";
    for (const name of ["gatePostureBadge", "isolationReducedBadge", "oscAttentionLabel", "oscStatusBadge"]) {
      expect(dockAgentsImport, name).toMatch(new RegExp(`\\b${name}\\b`));
    }
    expect(source).toContain("{#if gatePostureBadge(tab.launcher)}{@const gate = gatePostureBadge(tab.launcher)}");
    expect(source).toContain('data-testid="terminal-tab-no-gate" title={gate.title}> · {gate.label}</span>');
    expect(source).not.toMatch(/launcher === "agy"[^\n]*No gate/);
  });

  // O1: the isolation badge comes from what the session's own start reported,
  // through the same helper module, never from the launcher or the saved policy.
  it("labels a tab's reduced isolation from what its session reported", () => {
    expect(source).toContain("onIsolation={(isolation) => { tabIsolation = { ...tabIsolation, [tab.id]: isolation }; }}");
    expect(source).toContain("{@const reduced = isolationReducedBadge(tabIsolation[tab.id])}");
    expect(source).toContain('data-testid="terminal-tab-isolation-reduced" title={reduced.title}> · {reduced.label}</span>');
    expect(source).toContain("const { [id]: _isolation, ...isolations } = tabIsolation;");
  });

  it("includes orchestrated child shells in agentRowsHere and agentSessionsElsewhere via isSupervisedAgentSession", () => {
    expect(source).toContain("isSupervisedAgentSession,");
    expect(source).toContain(".filter((tab) => isSupervisedAgentSession(tab.launcher, tab.parentSessionId))");
    expect(source).toContain("isSupervisedAgentSession(session.launcher, session.parentSessionId) &&");
  });
});

describe("TerminalPanel reveal focus preservation and split-pane header focus", () => {
  it("passes one-shot preserveFocus from pane pointerdown through selectTab and revealedId into revealTab", () => {
    expect(source).toContain('import { shouldPreserveFocusOnPanePointerDown } from "../keyboard/terminalFocus";');
    const selectFn = source.slice(
      source.indexOf("function selectTab("),
      source.indexOf("function dropTab("),
    );
    expect(selectFn).toContain("options?: { preserveFocus?: boolean }");
    expect(selectFn).toContain("preserveFocusOnNextReveal = options?.preserveFocus === true;");

    const revealFn = source.slice(
      source.indexOf("function revealTab("),
      source.indexOf("function handleSectionChord("),
    );
    expect(revealFn).toContain("options: { focus?: boolean; preserveFocus?: boolean } = {}");
    expect(revealFn).toContain("if (session) session.reveal(cause, options);");

    const revealEffect = source.slice(
      source.indexOf("const revealedId = $derived"),
      source.indexOf("// Any split sibling brought on screen"),
    );
    expect(revealEffect).toContain("preserveFocus = preserveFocusOnNextReveal;");
    expect(revealEffect).toContain("preserveFocusOnNextReveal = false;");
    expect(revealEffect).toContain('if (preserveFocus) revealTab(id, "reveal", { preserveFocus: true });');

    const pointerDownIdx = source.indexOf("onpointerdown={(event) => {");
    expect(pointerDownIdx).toBeGreaterThan(-1);
    const pointerDownBlock = source.slice(pointerDownIdx, source.indexOf("ondragover=", pointerDownIdx));
    expect(pointerDownBlock).toContain("preserveFocus: shouldPreserveFocusOnPanePointerDown(event.target)");
  });

  it("makes the split-pane header programmatically focusable and falls back to revealTab when opener unmounts before Escape", () => {
    const headerIdx = source.indexOf('data-testid="terminal-split-pane-header"');
    expect(headerIdx).toBeGreaterThan(-1);
    const headerTag = source.slice(source.lastIndexOf("<div", headerIdx), source.indexOf(">", headerIdx) + 1);
    expect(headerTag).toContain('tabindex="-1"');

    const dismissIdx = source.indexOf("const tabContextMenuPopover = $derived({");
    expect(dismissIdx).toBeGreaterThan(-1);
    const dismissBlock = source.slice(dismissIdx, source.indexOf("const splitContextMenuPopover", dismissIdx));
    expect(dismissBlock).toContain("if (opener?.isConnected) restoreFocusTo(opener);");
    expect(dismissBlock).toContain('else if (activeId) revealTab(activeId, "reveal", { focus: true });');
  });
});

describe("dock Worktree toggle and auto-slugged agent isolation", () => {
  it("initializes the dock Worktree toggle from AgentDefaults and disables it for non-agent launchers or missing capability", () => {
    expect(source).toContain("defaultsToAgentWorktree($agentDefaultsStore.defaults)");
    expect(source).toContain('data-testid="terminal-worktree-toggle"');
    expect(source).toContain("Boolean(repoPath && onCreateAgentWorktree && isHandoffCapableLauncher(nextLauncher))");
    expect(source).toContain("disabled={!worktreeToggleAvailable || creatingWorktreePreset}");
    expect(source).toContain("aria-pressed={dockWorktreeEnabled && worktreeToggleAvailable}");
    expect(source).toContain("onclick={() => (dockWorktreeOverride = !dockWorktreeEnabled)}");
  });

  it("extracts launchAgentInWorktree with auto-slug generation, concurrency guard, repoPath re-check, and error surfacing", () => {
    const fnStart = source.indexOf("async function launchAgentInWorktree(");
    const fnEnd = source.indexOf("async function moveTabToMavi(", fnStart);
    expect(fnStart).toBeGreaterThan(-1);
    expect(fnEnd).toBeGreaterThan(fnStart);
    const fn = source.slice(fnStart, fnEnd);

    expect(fn).toContain("if (!baseRepo || !onCreateAgentWorktree || creatingWorktreePreset) return null;");
    expect(fn).toContain("options.slug ?? generateIsolatedWorktreeSlug(agentKind, tabState.tabs)");
    // One worktree creation path: launchAgentInWorktree builds on provisionSiblingWorktree.
    expect(fn).toContain("await provisionSiblingWorktree(slug)");
    expect(fn).toContain("return null;");
    expect(fn).toContain("openCheckoutTab(tabState, agentKind, {");
    expect(fn).not.toContain("newTab(");

    const provisionStart = source.indexOf("async function provisionSiblingWorktree(");
    const provisionEnd = source.indexOf("async function launchIsolatedAgentTab(", provisionStart);
    expect(provisionStart).toBeGreaterThan(-1);
    expect(provisionEnd).toBeGreaterThan(provisionStart);
    const provision = source.slice(provisionStart, provisionEnd);
    expect(provision).toContain("if (!baseRepo || !onCreateAgentWorktree || creatingWorktreePreset) return null;");
    expect(provision).toContain("creatingWorktreePreset = true;");
    expect(provision).toContain("const outcome = await onCreateAgentWorktree(targetPath, newBranch);");
    // Must surface worktree creation errors via sessionError/toastStore and never silently open a tab in the active checkout.
    expect(provision).toContain("if (!outcome.ok)");
    expect(provision).toContain("sessionError = message;");
    expect(provision).toContain("toastStore.error(message);");
    expect(provision).toContain("if (!repoPath || !sameRepo(repoPath, baseRepo, pathOpts)) return null;");
    expect(provision).toContain("creatingWorktreePreset = false;");
  });

  it("routes launchAgent, openBeside, and empty-state buttons through launchAgentInWorktree only for handoff-capable agents", () => {
    const shouldFnStart = source.indexOf("function shouldLaunchInWorktree(");
    const shouldFnEnd = source.indexOf("async function launchAgentInWorktree(", shouldFnStart);
    expect(source.slice(shouldFnStart, shouldFnEnd)).toContain("isHandoffCapableLauncher(kind)");

    const launchAgentStart = source.indexOf("async function launchAgent(");
    const launchAgentEnd = source.indexOf("function goToAgentSession(", launchAgentStart);
    const launchAgentBody = source.slice(launchAgentStart, launchAgentEnd);
    expect(launchAgentBody).toContain("if (shouldLaunchInWorktree(kind))");
    expect(launchAgentBody).toContain("await launchAgentInWorktree(kind)");
    expect(launchAgentBody).toContain("newTab(kind)");

    const openBesideStart = source.indexOf("async function openBeside(");
    const openBesideEnd = source.indexOf("async function closeListed(", openBesideStart);
    const openBesideBody = source.slice(openBesideStart, openBesideEnd);
    expect(openBesideBody).toContain("if (shouldLaunchInWorktree(launcher))");
    expect(openBesideBody).toContain("await launchAgentInWorktree(launcher)");

    const emptyStart = source.indexOf("{:else if tabState.tabs.length === 0}");
    const emptyEnd = source.indexOf("tabState.tabs as tab", emptyStart);
    const emptyBody = source.slice(emptyStart, emptyEnd);
    expect(emptyBody).toContain("if (shouldLaunchInWorktree(launcher.kind))");
    expect(emptyBody).toContain("void launchAgentInWorktree(launcher.kind)");
    expect(emptyBody).toContain("newTab(launcher.kind)");

    const presetStart = source.indexOf("async function openWorktreeAgentPreset(");
    const presetEnd = source.indexOf("function chooseSearchedTab(", presetStart);
    const presetBody = source.slice(presetStart, presetEnd);
    expect(presetBody).toContain("await launchAgentInWorktree(agentKind, { slug, extraTabSlots: 1 })");
  });
});

describe("one-click worktree launch and busy-checkout guard", () => {
  it("renders a one-click New Isolated Agent button beside + that provisions a worktree without askText", () => {
    const plusIdx = source.indexOf("data-terminal-new");
    const isolatedIdx = source.indexOf('data-testid="terminal-new-isolated-agent"');
    expect(plusIdx).toBeGreaterThan(-1);
    expect(isolatedIdx).toBeGreaterThan(plusIdx);

    const launchFn = source.slice(
      source.indexOf("async function launchIsolatedAgentTab("),
      source.indexOf("async function resolveCheckoutGuardInWorktree("),
    );
    expect(launchFn).toContain("generateIsolatedWorktreeSlug(");
    expect(launchFn).toContain("provisionSiblingWorktree(");
    expect(launchFn).toContain("openCheckoutTab(");
    expect(launchFn).not.toContain("askText(");
  });

  it("promotes New Isolated Agent above Split presets and moves Isolated Worktree Agent Split to the top of Split presets", () => {
    const launcherMenu = source.slice(
      source.indexOf('id="terminal-launcher-menu"'),
      source.indexOf("{#if tabContextMenu && mode === \"shell\"}"),
    );
    const instantIdx = launcherMenu.indexOf('data-testid="terminal-launcher-new-isolated-agent"');
    const splitHeaderIdx = launcherMenu.indexOf("Split presets");
    const worktreeSplitIdx = launcherMenu.indexOf('data-testid="terminal-preset-worktree-agent"');
    const shellPairIdx = launcherMenu.indexOf('data-testid="terminal-preset-shell-pair"');

    expect(instantIdx).toBeGreaterThan(-1);
    expect(splitHeaderIdx).toBeGreaterThan(instantIdx);
    expect(worktreeSplitIdx).toBeGreaterThan(splitHeaderIdx);
    expect(shellPairIdx).toBeGreaterThan(worktreeSplitIdx);
  });

  it("guards main-checkout agent launches and agent split presets while excluding plain shells", () => {
    const openBesideFn = source.slice(
      source.indexOf("async function openBeside("),
      source.indexOf("async function closeListed("),
    );
    expect(openBesideFn).toContain("isAgentDockLauncher(launcher)");
    expect(openBesideFn).toContain("guardMainCheckoutLaunch(");

    const shellPairFn = source.slice(
      source.indexOf("function openShellPairPreset()"),
      source.indexOf("function launchAgentShellPairPreset("),
    );
    expect(shellPairFn).not.toContain("guardMainCheckoutLaunch(");

    for (const fnName of [
      "function openAgentShellPairPreset()",
      "function openAgentDiffPreset()",
      "function openPairSplit()",
      "function openFullStackPreset()",
    ]) {
      const start = source.indexOf(fnName);
      expect(start, fnName).toBeGreaterThan(-1);
      const snippet = source.slice(start, start + 900);
      expect(snippet, fnName).toContain("guardMainCheckoutLaunch(");
    }

    expect(source).toContain('data-testid="terminal-checkout-guard-banner"');
    expect(source).toContain('data-testid="terminal-checkout-guard-worktree"');
    expect(source).toContain("Open in New Worktree");
    expect(source).toContain('data-testid="terminal-checkout-guard-share"');
    expect(source).toContain("Share Main Worktree");
  });
});

