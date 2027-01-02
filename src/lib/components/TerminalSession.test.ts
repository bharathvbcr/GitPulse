// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TerminalSession, {
  MAX_CROSS_REPO_PROBES,
  formatTerminalLinkTitle,
  hexColor,
  isTranslucentHexColor,
  probeTerminalLinkTarget,
  shouldRefit,
} from "./TerminalSession.svelte";
import type { ResolvedPathTarget } from "../files/explorerFolder";

/**
 * These contracts moved here with the PTY itself when tabs arrived: they were
 * written against TerminalPanel when it owned the single session, and they
 * describe session behaviour, not strip behaviour.
 */
const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "TerminalSession.svelte"),
  "utf8",
);

describe("TerminalSession refit guard", () => {
  const dims = (cols: number, rows: number) => ({ cols, rows });

  it("skips the fit when the proposed grid equals the live one", () => {
    expect(shouldRefit(dims(80, 24), dims(80, 24))).toBe(false);
  });

  it("refits when cols or rows actually change", () => {
    expect(shouldRefit(dims(80, 24), dims(81, 24))).toBe(true);
    expect(shouldRefit(dims(80, 24), dims(80, 25))).toBe(true);
  });

  it("skips on an unusable proposal instead of guessing a grid", () => {
    // Hidden panels and mid-layout containers make proposeDimensions()
    // return undefined; fitting then would throw or no-op with churn.
    expect(shouldRefit(dims(80, 24), null)).toBe(false);
    expect(shouldRefit(dims(80, 24), undefined)).toBe(false);
    expect(shouldRefit(dims(80, 24), dims(Number.NaN, 24))).toBe(false);
    expect(shouldRefit(dims(80, 24), dims(80, Number.POSITIVE_INFINITY))).toBe(false);
  });

  it("never resizes a hidden tab down to a degenerate grid", () => {
    // An inactive tab is display:none, so its ResizeObserver fires with a
    // zero rect on every strip change. Acting on that would tell the shell
    // its window is 1x1 and reflow the buffer for a tab nobody is looking at.
    expect(shouldRefit(dims(80, 24), dims(0, 0))).toBe(false);
    expect(shouldRefit(null, dims(0, 24))).toBe(false);
    expect(shouldRefit(dims(80, 24), dims(0.4, 24))).toBe(false);
  });

  it("refits once when there is no baseline yet but the proposal is usable", () => {
    expect(shouldRefit(null, dims(80, 24))).toBe(true);
    expect(shouldRefit(null, undefined)).toBe(false);
  });

  it("treats sub-pixel float noise as unchanged", () => {
    expect(shouldRefit(dims(80, 24), dims(80.4, 23.6))).toBe(false);
    expect(shouldRefit(dims(80, 24), dims(80.6, 24.4))).toBe(true);
  });
});

describe("TerminalSession hosted conversation records", () => {
  // S2-02: a view going away while its agent runs is not an end; the record
  // goes only once the process has ended.
  it("keeps a running agent's record when the view unmounts", () => {
    expect(source).toContain("if (hostedId && !hostedLive) hostedClaude.forget(hostedId);");
    expect(source).not.toMatch(/\n\s*if \(hostedId\) hostedClaude\.forget\(hostedId\);/);
  });

  // S2-02/S2-08: every end goes through the one decision, the exit and the
  // acknowledged Close alike.
  it("settles every end through settleConversation", () => {
    const exit = source.slice(source.indexOf("exit(event) {"), source.indexOf("reset() {"));
    expect(exit).toContain("settleHosted(event, event.id);");
    expect(exit).toContain('closed() { settleHosted("closed", null); }');
    expect(source).toContain("settleConversation(hostedClaude, conversation, end)");
  });

  // S2-01: the conversation is decided after the attach branch is known.
  it("decides a start's conversation in conversationForStart, never minting one for an attach", () => {
    expect(source).toContain("conversationForStart(hostedClaude, {");
    expect(source).toContain("attach: attachTo, resumeId, args: cfg.args,");
    expect(source).not.toContain("withSessionId(");
  });

  it("forgets absent conversations in settleHosted and offers signal-exit recovery for fresh agy tabs", () => {
    const settleBody = source.slice(
      source.indexOf("function settleHosted("),
      source.indexOf("async function resumeEnded()"),
    );
    expect(settleBody).toContain("hostedClaude.forget(conversation);");
    expect(settleBody).toContain("unindexedExitOffer(");
  });

  it("binds live Antigravity SessionStart metadata and opens active agent plan artifacts beside the terminal", () => {
    expect(source).toContain("agentEvents.subscribeAgentMeta(spawned.id");
    expect(source).toContain("hostedClaude.bindAgentMeta({");
    expect(source).toContain('"cmd_terminal_read_agent_artifact"');
    expect(source).toContain('data-testid="terminal-open-agent-plan"');
  });
});

describe("TerminalSession PTY contracts", () => {
  it("invokes every PTY session endpoint", () => {
    expect(source).toContain('"cmd_terminal_spawn"');
    expect(source).toContain('"cmd_terminal_write"');
    expect(source).toContain('"cmd_terminal_resize"');
    expect(source).toContain('"cmd_terminal_kill"');
  });

  it("constructs exactly one XTerm per session", () => {
    expect(source.match(/new XTerm\(/g)?.length).toBe(1);
  });

  it("starts on Unicode 11 widths, with Mode 2027 on offer, where it builds the terminal, before anything is written", () => {
    const buildBody = source.slice(source.indexOf("function buildXterm"), source.indexOf("function ensureTerm"));
    expect(source.match(/installUnicodeGraphemesAndMode2027\(/g)?.length).toBe(1);
    const install = buildBody.indexOf("installUnicodeGraphemesAndMode2027(");
    expect(install).toBeGreaterThan(-1);
    expect(buildBody).toContain("Unicode11Addon");
    expect(buildBody).toContain("UnicodeGraphemesAddon");
    // The Rust engine counts by Unicode 11, and a screen can be handed from one to the other.
    expect(buildBody).toMatch(/UnicodeGraphemesAddon,\s+false,\s+\);/);
    // Its font parser must not be able to keep a terminal from opening.
    expect(source).not.toMatch(/^\s*import [^;]*"@xterm\/addon-ligatures"/m);
    expect(source).toContain('await import("@xterm/addon-ligatures")');
    // Nothing is written, resized or opened before the width table is active.
    const firstUse = buildBody.search(/created\.(write|input|open|resize)\(/);
    expect(firstUse === -1 || firstUse > install).toBe(true);
  });

  it("builds its xterm options from the shared owners, not literals", () => {
    const buildBody = source.slice(
      source.indexOf("function buildXterm"),
      source.indexOf("function ensureTerm"),
    );
    expect(buildBody).toContain("scrollback: sessionScrollback()");
    expect(buildBody).toContain("...macOptionOptions(get(hostPlatform).os, get(interfaceStore).terminalOptionAsMeta)");
    expect(buildBody).not.toMatch(/scrollback:\s*\d/);
  });

  it("releases scrollback only for an ended session that is off screen", () => {
    expect(source).toContain("shouldReleaseEndedBuffer(exited ? \"exited\" : \"running\", onscreen)");
    // The release puts the configured limit back once the trim is done; a
    // terminal left at 0 reflows into a buffer shorter than its screen.
    // Read inside untrack(), through the same derived the live-limit effect uses.
    const releaseCall = "releaseEndedScrollback(current, scrollbackSetting)";
    expect(source).toContain(releaseCall);
    // Once per release: a second trim after the hidden dock was fitted to a
    // sliver discards the rows that reflow back onto the last screen.
    const onceGuard = source.indexOf("if (endedReleased) return;");
    expect(onceGuard).toBeGreaterThan(-1);
    expect(onceGuard).toBeLessThan(source.indexOf(releaseCall));
    // The trim keeps the last screen, so a return that stopped at a
    // non-empty viewport would throw the scrollback away. The hydrator
    // resets and replays instead (snapshot, then host transcript, then tail).
    expect(source).not.toContain("if (retainedOutput().trim()) return;");
    expect(source).toContain("void endedHydrator.restore({");
    expect(source).toContain("runId: linkedRunId");
    expect(source).toContain("exitBanner: endedExitBanner");
    expect(source).toContain("isActive: () => !disposed && exited && onscreen && term === current && nativeSessionId === sessionId");
    // A restart or resume reset the screen before `exited` went false; the
    // old output must not be written into the new session, and an unmount
    // must not let a late read write into a disposed terminal.
    expect(source).toContain("if (!exited) { endedTrimmed = false; endedHydrator.clearForRestart(id); return; }");
    expect(source).toContain("endedHydrator.clearForRestart(tabId);");
    expect(source).toContain("endedHydrator.invalidate();");
    // Clear Scrollback while the host read is still out: the read is
    // abandoned before anything is cleared, so it cannot put the history back.
    const clear = source.slice(source.indexOf("  export function clearScrollback() {"), source.indexOf("  function scrollToLatest() {"));
    const abandoned = clear.indexOf("endedHydrator.invalidate();");
    expect(abandoned).toBeGreaterThan(-1);
    expect(abandoned).toBeLessThan(clear.indexOf("term?.clear();"));
    // The replay is old output: it runs under the same `replaying` guard as
    // a re-attached session's, so an OSC 52 or a frame probe in it is not
    // done again, and xterm's replies to it are not sent anywhere.
    expect(source).toContain("onReplay(active) { if (term === current) { replaying = active; endedReplaying = active; } },");
    expect(source).toContain("if (endedReplaying && isTerminalReplyOnly(data)) return;");
    // The replay resets xterm, which disposes its markers. What stands on
    // them is cleared with it (as a restart does); only a host transcript,
    // which carries OSC 133, rebuilds the blocks and decorations.
    const onReset = source.slice(source.indexOf("        onReset() {"), source.indexOf("        onReplay(active)"));
    for (const cleared of ["commandDecorations.clear();", "commandBlocks.clear();", "hasCompletedBlock = false;", "searchKey = null;"]) {
      expect(onReset).toContain(cleared);
    }
    // Hidden again mid-read: the kept screen is not cached as the scrollback.
    expect(source).toContain("if (!wasHydrating) {");
    // The exit hook writes the last output and the banner in the task that
    // sets `exited`, and xterm reads them later: the capture and the trim
    // wait for that read, and are dropped when the tab came back, restarted
    // or was torn down first.
    const deferred = source.indexOf("afterPendingWrites(current, () => {");
    expect(deferred).toBeGreaterThan(-1);
    const staleGuard = source.indexOf("if (turn !== endedRelease || disposed || term !== current || !exited || onscreen) return;");
    expect(staleGuard).toBeGreaterThan(deferred);
    expect(source.indexOf("scrollbackSnapshots.capture(id,")).toBeGreaterThan(staleGuard);
    expect(source.indexOf(releaseCall)).toBeGreaterThan(source.indexOf("rememberEndedTail(id, tail);"));
    // A tab that came back before the trim still has its scrollback: no reset, no replay.
    const untrimmed = source.indexOf("if (!endedTrimmed) return;");
    expect(untrimmed).toBeGreaterThan(-1);
    expect(untrimmed).toBeLessThan(source.indexOf("void endedHydrator.restore({"));
    // An abandoned host read put nothing back, so the next return asks again.
    expect(source).toContain('if (result.kind !== "aborted" && term === current) endedTrimmed = false;');
  });

  it("applies the Option-as-Meta setting to live sessions", () => {
    expect(source).toContain("$interfaceStore.terminalOptionAsMeta");
    expect(source).toContain("term.options.macOptionIsMeta = options.macOptionIsMeta");
    expect(source).toContain("term.options.macOptionClickForcesSelection = options.macOptionClickForcesSelection");
  });

  it("decouples creation from attachment: ensureTerm never opens a container", () => {
    const ensureBody = source.slice(
      source.indexOf("function ensureTerm"),
      source.indexOf("function refitIfResized"),
    );
    expect(ensureBody).not.toContain(".open(");
  });

  it("guards ResizeObserver refits with proposeGrid + shouldRefit", () => {
    const refitBody = source.slice(
      source.indexOf("function refitIfResized"),
      source.indexOf("function launcherConfig"),
    );
    expect(refitBody).toContain("proposeGrid(term)");
    expect(refitBody).toContain("shouldRefit(");
    expect(refitBody).toContain("term.resize(proposed.cols, proposed.rows)");
  });

  it("keeps the resize IPC wired to real dimension changes via onResize", () => {
    const onResizeBody = source.slice(
      source.indexOf("created.onResize("),
      source.indexOf("created.onTitleChange("),
    );
    expect(onResizeBody).toContain("lifecycle?.resize(rows, cols, fitCause)");
    expect(source).toContain('resize: (sessionId, rows, cols) => invoke("cmd_terminal_resize"');
  });

  // Rendered in harness/terminal.html: "terminal palette follows the
  // completed theme transition", "theme switch preserves sessions".
  it("gives a terminal created between theme emissions the current palette", () => {
    const effectIdx = source.indexOf("$themeStore;");
    expect(effectIdx).toBeGreaterThan(-1);
    expect(source.slice(0, effectIdx)).toContain("theme: termTheme()");
  });
  it("reserves one fixed-height status row instead of swapping py-2/py-1.5 strips", () => {
    expect(source).not.toContain("py-2 border-t");
    expect(source).not.toContain("py-1.5 border-t");
    expect(source).toContain("px-4 h-8");
  });

  it("journals the session against the repository that started it", () => {
    expect(source).toMatch(/harnessStore\.recordAction\(\{\s+repoPath,/);
    expect(source).toContain("not gate-checked");
  });

  it("kills a session whose spawn landed after the component went away", () => {
    // Teardown can run while cmd_terminal_spawn is pending; without this the
    // late response adopts a backend session with no owner.
    // Ownership moved into the tested sessionLifecycle controller. The
    // component must hand over disposal before releasing its renderer.
    const cleanupIdx = source.indexOf("disposed = true;");
    expect(cleanupIdx).toBeGreaterThan(-1);
    expect(source.indexOf("lifecycle?.dispose();", cleanupIdx)).toBeGreaterThan(cleanupIdx);
    expect(source).toContain("return createSessionLifecycle({");
    expect(source).not.toContain("adopt(spawned)");
  });

  it("releases its bus subscription on teardown, not just its session", () => {
    const cleanupIdx = source.indexOf("disposed = true;");
    expect(source.indexOf("lifecycle?.dispose();", cleanupIdx)).toBeGreaterThan(cleanupIdx);
  });

  it("spawns from mount, never from an effect that can re-run", () => {
    // repoStore republishes a fresh object every ~6s status poll, and the
    // panel's old spawn-in-an-effect had to be memoised against that or it
    // would kill and respawn the user's live shell per emission. Mount cannot
    // see those emissions at all — but only while no effect spawns.
    const mountIdx = source.indexOf("onMount(() => {");
    expect(mountIdx).toBeGreaterThan(-1);
    const mountBody = source.slice(mountIdx, source.indexOf("$effect(", mountIdx));
    expect(mountBody).toContain("void spawnPty();");

    // Mount starts once. The other two are the bypass acknowledgement's
    // answers — both user gestures, neither reactive. Named rather than
    // counted: a bare count would let any third call site through, and the
    // thing being guarded is *which* code may start a session, not how many
    // places do.
    const SPAWN_SITES = ["acknowledgeBypass", "declineBypass"];
    expect(source.match(/void spawnPty\(\)/g)?.length).toBe(SPAWN_SITES.length + 1);
    for (const site of SPAWN_SITES) {
      const start = source.indexOf(`function ${site}(`);
      expect(start, `${site} is not a plain function`).toBeGreaterThan(-1);
      const body = source.slice(start, source.indexOf("\n  }", start));
      expect(body, `${site} does not start the session`).toContain("void spawnPty();");
    }
    const restartBody = source.slice(
      source.indexOf("export function restart()"),
      source.indexOf("export function reveal("),
    );
    expect(restartBody).toContain("void lifecycle?.restart();");

    // No effect body reaches spawnPty.
    for (const body of source.split("$effect(").slice(1)) {
      expect(body.slice(0, body.indexOf("});"))).not.toContain("spawnPty");
    }
  });

  // Rendered in harness/terminal.html: "painted output is acknowledged to
  // the PTY", "a corrupt chunk acknowledges its reserved length", "a live
  // oversized chunk stays on the status row". What the fixture cannot reach
  // is teardown in the middle of a flood: credit released, then the owed
  // acknowledgements flushed while the lifecycle can still report.
  it("releases reserved credit and flushes owed acknowledgements on teardown, in that order", () => {
    const cleanupIdx = source.indexOf("disposed = true;");
    const released = source.indexOf("credit.releaseAll()", cleanupIdx);
    const flushed = source.indexOf("acks.flush();", cleanupIdx);
    expect(released).toBeGreaterThan(cleanupIdx);
    expect(released).toBeLessThan(source.indexOf("term?.dispose()", cleanupIdx));
    expect(flushed, "teardown sends what is owed").toBeGreaterThan(released);
    expect(flushed, "while the lifecycle can still report a failure").toBeLessThan(
      source.indexOf("lifecycle?.dispose()", cleanupIdx),
    );
  });
  // Backspace, held Backspace, an ordinary letter, the helper textarea's
  // writing-tool refusal and the keyCode 229 resend are rendered in
  // harness/terminal.html; tab chords are claimed before xterm writes them
  // ("close chord kills only its session", "a held close chord does not
  // repeat", which reads the shell's writes).
});

/**
 * xterm parses `#rgb`/`#rgba`/`#rrggbb`/`#rrggbbaa` itself and pushes anything
 * else through a canvas probe that throws when the sampled alpha is not 255
 * (`css.toColor`, @xterm/xterm 6.0.0). `getComputedStyle` returns a
 * translucent token as `rgba(...)`, which is exactly the form that throws — so
 * a terminal on a glass surface depends on this conversion, not on taste.
 */
describe("TerminalSession surface colour", () => {
  it("re-spells a translucent computed colour as hex xterm can parse", () => {
    expect(hexColor("rgba(20, 26, 41, 0.5)")).toBe("#141a2980");
    expect(hexColor("rgb(20 26 41 / 0.5)")).toBe("#141a2980");
  });

  it("drops the alpha byte when the surface is opaque", () => {
    // `#rrggbb` and `#rrggbbaa` are both accepted; the shorter one keeps the
    // opaque case identical to what the terminal was given before.
    expect(hexColor("rgb(20, 26, 41)")).toBe("#141a29");
    expect(hexColor("rgba(20, 26, 41, 1)")).toBe("#141a29");
  });

  it("spells the transparent keyword as hex too", () => {
    // `transparent` is a keyword rather than a function, and it takes the same
    // canvas path — where it samples alpha 0 and throws exactly as a
    // translucent `rgba()` does.
    expect(hexColor("transparent")).toBe("#00000000");
  });

  it("passes through anything it cannot read rather than guessing", () => {
    // xterm's parser handles far more than this does; mangling a colour it
    // would have understood is worse than handing it over untouched.
    expect(hexColor("#141a29")).toBe("#141a29");
    expect(hexColor("color-mix(in srgb, red, blue)")).toBe("color-mix(in srgb, red, blue)");
    expect(hexColor("rgb(20, 26)")).toBe("rgb(20, 26)");
  });

  it("reads the terminal's own token, and enables allowTransparency only when the surface is translucent", () => {
    // `--bg-surface` has a second runtime reader — the graph's node stroke —
    // and a stroke is not a fill. `allowTransparency` must be set before
    // `open()`, so it belongs in the constructor options, keeping the opaque
    // WebGL fast-path when alpha is 1.0.
    expect(source).toContain('hexColor(v("--bg-terminal"');
    expect(source).toContain("allowTransparency: isTranslucentHexColor(termTheme().background)");
    expect(isTranslucentHexColor("#141a29")).toBe(false);
    expect(isTranslucentHexColor("#141a29ff")).toBe(false);
    expect(isTranslucentHexColor("#123f")).toBe(false);
    expect(isTranslucentHexColor("#141a2980")).toBe(true);
    expect(isTranslucentHexColor("#00000000")).toBe(true);
    expect(isTranslucentHexColor("#1238")).toBe(true);
    // The block cursor's glyph colour is a foreground and stays opaque.
    expect(source).toContain('cursorAccent: v("--bg-surface"');
  });

  it("opens split file links in hosted worktrees with subdir fallbackPath, passes hintArtifactDir, and clears OSC 7501 badges on clear", () => {
    expect(source).not.toContain("!checkout && onOpenFileSplit");
    expect(source).not.toContain("!checkout && artifact.repo_relative_path");
    expect(source).toContain("onOpenFileSplit?.(resolved.path, resolved.line, resolved.column, resolved.fallbackPath)");
    expect(source).toContain("hintArtifactDir:");
    expect(source).toContain('parsed.state === "clear" ? null : parsed');
    // Spec 004 T-41: a status reaches the tab only through the origin check,
    // and every clear goes through it too, so a late read cannot revive one.
    expect(source).toContain('if (parsed) osc7501Origin.onStatus(parsed.state === "clear" ? null : parsed);');
    expect(source).not.toContain("onAgentStatus?.(parsed");
    expect(source).not.toContain("onAgentStatus?.(null)");
    expect(source).toContain("emit: (status) => onAgentStatus?.(status),");
  });
});

describe("TerminalSession linkification", () => {
  it("registers a link provider and releases it with the session", () => {
    // A provider outliving its terminal keeps the whole buffer reachable, and
    // xterm goes on calling it against a disposed emulator.
    expect(source).toContain("registerLinkProvider(");
    expect(source).toContain("linkProvider?.dispose()");
    expect(source).toContain("linkProvider = null");
  });

  it("routes both link paths through the one policy function", () => {
    // The detected spans and the OSC 8 hyperlinks are different code paths in
    // xterm. If either reached an opener without `resolveLinkAction`, the
    // scheme allowlist and the repository containment check would apply to
    // one kind of link and not the other.
    const activations = [...source.matchAll(/activate: \([^)]*\) => \{([^}]*)\}/g)].map(m => m[1]);
    expect(activations.length).toBeGreaterThanOrEqual(2);
    for (const body of activations) expect(body).toContain("activateLink(");
    // `activateLink` is the only caller of the openers, and it asks first.
    expect(source).toContain("const action = resolveLinkAction(text, workPath)");
    expect(source.indexOf("resolveLinkAction(text, workPath)"))
      .toBeLessThan(source.indexOf("await openExternal("));
  });

  it("keeps xterm's own OSC 8 protocol filter switched on", () => {
    // xterm applies this in its OSC provider only, so it is a second layer
    // over that path rather than a replacement for the module's allowlist.
    expect(source).toContain("allowNonHttpProtocols: false");
  });

  it("will not open a file into a different repository's checkout", () => {
    // `selectFilePath` acts on whichever repository tab is active, not on the
    // one this terminal belongs to.
    expect(source).toContain("activePath !== repoPath");
  });

  // A file link's reveal reaching the viewer is rendered: "the viewer lands on
  // the line the reference named", "the viewer reports the revealed line as
  // selected".
  it("maps buffer columns from cell widths rather than string offsets", () => {
    // A double-width glyph is one string index and two cells; reading the
    // offset as the column drags every later link range to the left.
    expect(source).toContain("cell.getWidth()");
    expect(source).toContain("if (cellWidth === 0) continue;");
  });
});

describe("TerminalSession prompt box", () => {
  it("shows the prompt box for agent launchers only, behind its preference", () => {
    expect(source).toContain('{#if launcher !== "shell" && $interfaceStore.terminalAgentComposer}');
  });

  it("renders it outside the xterm container, whose paste and key capture would take its input", () => {
    const containerAt = source.indexOf("bind:this={container}");
    const composerAt = source.indexOf("<AgentComposer");
    const statusRowAt = source.indexOf('{#if error || exited || spawning || shellPath || hoveredLink');
    expect(containerAt).toBeGreaterThan(0);
    expect(composerAt).toBeGreaterThan(containerAt);
    expect(statusRowAt).toBeGreaterThan(composerAt);
    // The container's box closes before the composer opens.
    const between = source.slice(containerAt, composerAt);
    const opens = (between.match(/<div\b/g) ?? []).length;
    const closes = (between.match(/<\/div>/g) ?? []).length;
    expect(closes).toBeGreaterThanOrEqual(opens);
  });

  it("sends through the session's own input path, then Return", () => {
    expect(source).toContain("return insertChecked(body, { focus: false, pasted: (end) => { pasted = end; } });");
    expect(source).toContain('to.input("\\r", true);');
  });

  it("holds Send while the agent is asking a question, by hook attention or OSC status", () => {
    expect(source).toContain("blocking: isBlockingAttention(liveActivity?.attention),");
    expect(source).toContain('oscBlocked: attentionLabel?.startsWith("Needs input") ?? false,');
    expect(source).toContain("hold: () => composerHoldReason,");
    expect(source).toContain("hold={composerHoldReason}");
  });

  it("sends Return only to the session that took the text", () => {
    expect(source).toContain("target = { term: term ?? leaving, lifecycle };");
    expect(source).toContain('if (lifecycle !== target.lifecycle || (to !== target.term && !changedEngine(target.term))) return "The session restarted before the prompt was submitted.";');
  });
});

describe("TerminalSession accessibility", () => {
  it("takes screen reader mode from the app-wide setting and OS detection, applies it live, and mounts the accessible command bar", () => {
    expect(source).toContain("screenReaderMode: resolveScreenReaderActive(");
    // Someone enabling it has assistive technology running now; making them
    // restart every shell to be read is not an answer.
    expect(source).toContain("term.options.screenReaderMode = on");
    expect(source).toContain("<AccessibleTerminalInput");
  });

  it("gives the command bar to plain shells only, and holds it while an agent inside the shell is asking", () => {
    expect(source).toContain("{:else if screenReaderSetting && plainShell}");
    expect(source).not.toContain("{:else if screenReaderSetting}");
    const start = source.indexOf("export function submitAccessibleCommand(");
    expect(source.slice(start, source.indexOf("const payload", start))).toContain(
      "if (disposed || exited || !plainShell || commandHoldReason !== null) return false;",
    );
    expect(source).toContain("hold={commandHoldReason}");
  });
});

describe("TerminalSession task link", () => {
  it("an ended resumed conversation links back to its task, as an ended attempt does", () => {
    // Only `taskRunId` offered "Open task": a resumed conversation knows the
    // attempt it continues (`resume.runId`) and its task lists it, but the
    // ended tab left the reader with no way back there.
    expect(source).toContain("const linkedRunId = $derived(taskRunId ?? resume?.runId ?? null)");
    expect(source).toContain("{#if linkedRunId}");
    expect(source).toContain("await openTaskForRun(linkedRunId)");
  });
});

describe("TerminalSession GPU wiring", () => {
  it("tells the renderer the setting separately from the attendance, names the canvas that was lost, and says when it draws without the GPU", () => {
    expect(source).toContain("gpu?.sync(want, enabled)");
    expect(source).toContain("gpu?.lose(event.target)");
    expect(source).toContain("refresh: () => t.refresh(0, t.rows - 1)");
    expect(source).toContain("data-terminal-gpu-note");
    expect(source).toContain("Drawing without GPU after a graphics reset");
  });

  it("clears the WebGL glyph atlas on theme flips, coalesces frame writes behind syncFrames, fits synchronously on reveal, and snapshots visual ANSI scrollback", () => {
    const themeBody = source.slice(
      source.indexOf("function applyTheme()"),
      source.indexOf("function linkBuffer("),
    );
    expect(themeBody).toContain("gpu?.clearAtlas();");
    expect(source).toContain("new SerializeAddon()");
    expect(source).toContain("rafWrites.enqueue(bytes, written)");
    const cleanupIdx = source.indexOf("disposed = true;");
    expect(source.indexOf("rafWrites.discard()", cleanupIdx)).toBeLessThan(
      source.indexOf("credit.releaseAll()", cleanupIdx),
    );
    const revealStart = source.indexOf("export function reveal(");
    const revealBody = source.slice(revealStart, source.indexOf("\n  }", revealStart));
    expect(revealBody.indexOf('fitNow(cause);')).toBeGreaterThan(-1);
    expect(revealBody.indexOf('fitNow(cause);')).toBeLessThan(revealBody.indexOf('fits.settle(undefined, cause);'));
    expect(source).toContain("scrollbackSnapshots.capture(");
    // The snapshot is taken back by the ended-tab hydrator on return.
    expect(source).toContain("createEndedHydrator()");
  });
});

describe("TerminalSession bypass prompt and status announcements", () => {
  const prompt = source.slice(
    source.indexOf("data-terminal-acknowledge"),
    source.indexOf('data-testid="bypass-decline"'),
  );

  it("does not claim modality over the app, and names itself", () => {
    expect(prompt.length).toBeGreaterThan(0);
    expect(source).not.toContain("aria-modal");
    expect(prompt).toContain('role="alertdialog"');
    expect(prompt).toContain("aria-labelledby=");
    expect(prompt).toContain("aria-describedby=");
  });

  it("focuses the safer answer, only for the tab being looked at", () => {
    expect(source).toContain("bind:this={declineButton}");
    const effect = source.slice(source.indexOf("if (!awaitingAcknowledgement || !active) return;"));
    const body = effect.slice(0, effect.indexOf("\n  });"));
    expect(body).toContain("tick()");
    expect(body).toContain("declineButton?.focus({ preventScroll: true })");
    expect(body).toContain("awaitingAcknowledgement && active");
  });

  it("hands focus back to the grid after either answer, for the active tab only", () => {
    const hand = source.slice(source.indexOf("async function handBackFocus()"));
    const handBody = hand.slice(0, hand.indexOf("\n  }"));
    expect(handBody).toContain("await tick();");
    expect(handBody).toContain("if (active) term?.focus();");
    for (const site of ["acknowledgeBypass", "declineBypass"]) {
      const start = source.indexOf(`async function ${site}(`);
      expect(start, `${site} is not async`).toBeGreaterThan(-1);
      expect(source.slice(start, source.indexOf("\n  }", start))).toContain("await handBackFocus();");
    }
  });

  it("sends every way back to a waiting tab to the safer answer, not the grid", () => {
    // `reveal()` is the tab's one focus seam: the panel calls it after Escape
    // closes a menu, and the Sessions list and notifications call it through
    // the registry, while `active` and the prompt do not change.
    const start = source.indexOf("export function reveal(");
    const body = source.slice(start, source.indexOf("\n  }", start));
    const ask = body.indexOf("if (awaitingAcknowledgement) declineButton?.focus({ preventScroll: true });");
    expect(ask).toBeGreaterThan(-1);
    expect(ask).toBeLessThan(body.indexOf("findInput?.focus()"));
    expect(ask).toBeLessThan(body.indexOf("term?.focus()"));
    expect(body).toContain("else if (findOpen)");
  });

  it("keeps each effect's comment on the effect it describes", () => {
    // The refit comment sits directly on the effect that reveals the tab.
    expect(source).toMatch(
      /terminal must not paint a stale grid in between\.\n   \*\/\n  \$effect\(\(\) => \{\n    if \(active\) reveal\(\);/,
    );
  });

  it("mounts one polite live region before any status text can land in it", () => {
    const { body } = render(TerminalSession, {
      props: { repoPath: "/r", tabId: "t1", launcher: "shell", active: true, onTitle: () => {}, onChord: () => false },
    });
    // Present and empty while nothing is spawning or ended: the region exists
    // first, and the words arrive in it.
    expect(body).toMatch(/<span class="sr-only" role="status" aria-live="polite" data-terminal-announcer="">\s*<\/span>/);
    expect(source).toContain("const statusAnnouncement = $derived(spawning ? startingLabel : !error && exited ? endedLabel : error ? \"\" : startNoticeLabel);");
    const region = source.indexOf("data-terminal-announcer");
    expect(region).toBeGreaterThan(source.indexOf("<div class=\"h-full w-full flex flex-col min-h-0 min-w-0\">"));
    expect(region).toBeLessThan(source.indexOf("{#if spawning}"));
    expect(region).toBeLessThan(source.indexOf("{#if error || exited || spawning"));
  });

  it("hides the visible spawn and exit text from assistive technology instead of announcing it twice", () => {
    expect(source).toMatch(/<span aria-hidden="true"[^>]*>\{startingLabel\}<\/span>/);
    expect(source).toMatch(/<span aria-hidden="true"[^>]*>\{endedLabel\}<\/span>/);
    expect(source).not.toMatch(/<span role="status"[^>]*>\{(?:startingLabel|endedLabel)\}/);
  });

  it("announces the error assertively, in full", () => {
    // The text is the error itself, or, for a trust refusal, the sentence that
    // names the Trust button beside it; never a truncated or tooltip-only one.
    const alert = source.match(/<span role="alert"[^>]*>\{(?:error|trustNeeded[\s\S]*?: error)\}<\/span>/)?.[0] ?? "";
    expect(alert).not.toBe("");
    expect(alert).not.toContain("truncate");
    expect(alert).toContain("break-words");
    expect(alert).toContain("max-h-24");
    // The text is in the node, not only in a tooltip.
    expect(alert).not.toContain("title=");
  });

  it("falls back to native Finder file pasteboard URLs before raw filename text", () => {
    expect(source).toContain("clipboardMayHoldFiles(");
    expect(source).toContain('invoke<string[]>("cmd_terminal_clipboard_files")');
    const pasteIdx = source.indexOf("const onPasteCapture =");
    expect(pasteIdx).toBeGreaterThan(-1);
    const pasteBody = source.slice(pasteIdx, source.indexOf("const onEraseCapture =", pasteIdx));
    // DataTransfer must be read synchronously before any async IPC call neuters clipboardData.
    expect(pasteBody.indexOf("extractClipboardImageFile(event.clipboardData)")).toBeLessThan(
      pasteBody.indexOf('invoke<string[]>("cmd_terminal_clipboard_files")'),
    );
    expect(pasteBody).toContain("formatPaths(paths)");
  });

  it("registers bounded OSC 133 gutter decorations with 1-click Ask agent on non-zero exit and clears them on reset/unmount", () => {
    expect(source).toContain("createCommandDecorationRing(");
    expect(source).toContain("created.registerDecoration(");
    expect(source).toContain("formatFailedCommandForAgent(");
    expect(source).toContain("terminal-osc133-ask-agent");
    expect(source).toContain("commandDecorations.clear()");
  });

  it("polls cmd_terminal_listening_ports via createAdaptiveTimer only while onscreen with no devServerUrl yet", () => {
    expect(source).toContain("createAdaptiveTimer(");
    expect(source).toContain('invoke<number[]>("cmd_terminal_listening_ports"');
    expect(source).toContain("if (Array.isArray(ports)) devServerUrl = devServer.answer(ports);");
  });

  it("shows the Preview chip only for a port the session listens on, and takes it down when the server stops", () => {
    // A URL in the output is a hint; it never sets the chip by itself.
    expect(source).toMatch(/if \(readyUrl\) \{\s*devServer\.hint\(readyUrl\);\s*askDevServerRadar\(\);/);
    expect(source).not.toContain("devServerUrl = readyUrl");
    // A shown chip is asked about again on its own cadence and when a command finishes.
    expect(source).toContain("createAdaptiveTimer(() => askDevServerRadar(), DEV_SERVER_RECHECK_MS)");
    expect(source).toContain("devServerUrl = devServer.answer(ports, options);");
    expect(source).toContain("if (!devServerUrl || devServerUrl === dismissedDevServerUrl || !onscreen");
    // Replayed history names no server running now.
    expect(source).toMatch(/const readyUrl = replay\s*\?\s*null\s*:\s*scanChunkForServerUrl\(/);
    const finished = source.slice(source.indexOf('if (mark.kind === "command_finished") {'));
    expect(finished.slice(0, 400)).toContain("if (devServerUrl) askDevServerRadar({ commandEnded: true });");
    // A restarted or ended session shows nothing.
    expect(source).toContain("devServerUrl = null;\n            devServer.reset();");
    expect(source).toMatch(/if \(exited\) \{[^}]*devServer\.reset\(\);\s*devServerUrl = null;/);
  });

  it("threads fork-session launches through conversationForStart with a fresh sessionId and resumes forkedId on restart", () => {
    expect(source).toContain("let forkedId: string | null = null;");
    expect(source).toContain("const resumeId = resumeOverride ?? forkedId ?? resume?.sessionId ?? null;");
    expect(source).toContain("const fork = Boolean(!hadResumeOverride && !forkedId && !attachTo && resume?.fork && resumeId);");
    expect(source).toContain("sessionId: !spawnResume || spawnResume.fork ? hostedId : null,");
    expect(source).toContain("if (resume?.fork && !forkedId) forkedId = hostedId;");
  });

  it("wires Select-to-Copy, capture copy clipboard preservation, write-only OSC 52, per-block actions, viewport context menu, and one-shot initialCommand", () => {
    expect(source).toContain("createSelectToCopyController(");
    expect(source).toContain("created.onSelectionChange(");
    expect(source).toContain("created.parser.registerOscHandler(52,");
    expect(source).toContain("parseOsc52(payload)");
    // Spec 004 T-04: the handler routes every write through the tab's consent
    // gate; nothing in it copies directly.
    expect(source).toContain("if (decoded !== null) void osc52Gate.write(decoded);");
    expect(source).not.toContain('void copyAndFlash(decoded, "Copied via OSC 52"');
    expect(source).toContain('data-testid="terminal-osc52-ask"');
    expect(source).toContain('onclick={() => osc52Gate.answer("allow")}');
    expect(source).toContain('onclick={() => osc52Gate.answer("deny")}');
    expect(source).toContain("return foregroundName(context);");
    expect(source).toContain("osc7Tracker.onPayload(payload);");
    expect(source).toContain('host.addEventListener("copy", onCopyCapture, true)');
    expect(source).toContain("normalizeSelectedText(term.getSelection())");
    expect(source).toContain("mouseTrackingMode");
    expect(source).toContain("terminal-osc133-copy-block");
    expect(source).toContain("terminal-osc133-rerun-shell");
    expect(source).toContain("terminal-viewport-context-menu");
    expect(source).toContain("terminal-copied-flash");
    expect(source).toContain("out:popoverExit");
    expect(source).toContain("takeInitialCommand()");
    // Enter goes with a command Waylode was given, not with text read from a screen.
    expect(source).toContain("if (trimmed) return { text: `${trimmed}\\n`, insert: false };");
    expect(source).toContain("return insertCommand ? { text: insertCommand, insert: true } : null;");
    // As a paste (planInsert), and to no pane that another one's Enter reaches.
    expect(source).toContain('if (broadcasting) return "broadcast input was turned on";');
    expect(source).toContain('if (!lifecycle?.write("")) return refused;');
    expect(source).toContain("if (!term?.modes.bracketedPasteMode && !/^[ -~]*$/.test(text)) return ");
    // With `pasted` given, insertChecked does not type what could not be pasted.
    expect(source).toContain("return insertChecked(text, { focus: false, pasted });");
    expect(source).toContain('return typeRaw(text) ? null : "That session took no input.";');
    expect(source.match(/onInsertInNewShell\(/g)).toEqual(source.match(/onInsertInNewShell\(plan\.text, /g)?.map(() => "onInsertInNewShell("));
  });

  it("offers HTML preview and code+preview actions when right-clicking an HTML link, bare HTML cell token, or selected HTML path", () => {
    expect(source).toContain("isCellInTerminalRange(hoveredLinkRange, pointerCell.row1, pointerCell.col1)");
    expect(source).toContain("resolveTerminalHtmlCandidate(hoveredAtPointer, workPath, activeCwdSubdir)");
    expect(source).toContain("resolveTerminalHtmlCandidate(pointerToken, workPath, activeCwdSubdir)");
    expect(source).toContain("resolveTerminalHtmlCandidate(selected, workPath, activeCwdSubdir)");
    expect(source).toContain("extractTerminalTokenAtCell(linkBuffer(current), cell.row1, cell.col1)");
    expect(source).toContain('data-testid="terminal-ctx-html-preview"');
    expect(source).toContain('data-testid="terminal-ctx-html-split"');
    expect(source).toContain('data-testid="terminal-ctx-html-code"');
    // Snapshot the Svelte 5 `{@const}` target before `closeContextMenu` clears `$state`
    expect(source).toContain("const target = htmlTarget;");
    expect(source).toContain('openContextHtml(target, "preview"); }, { focusTerminal: false }');
    expect(source).toContain('openContextHtml(target, "split"); }, { focusTerminal: false }');
    expect(source).toContain('openContextHtml(target, "code"); }, { focusTerminal: false }');
    expect(source).toContain("requestHtmlViewMode(workPath, target.path, mode, Date.now(), target.fallbackPath)");
  });

  it("gives .svg paths Preview hover verb parity and right-click Preview, Code & Preview, and SVG Code actions", () => {
    expect(source).toContain('(isHtmlFile(action.path) || isSvgFile(action.path)) && action.line === null ? "Preview" : "Open"');
    expect(source).toContain("resolveTerminalSvgCandidate(hoveredAtPointer, workPath, activeCwdSubdir)");
    expect(source).toContain("resolveTerminalSvgCandidate(pointerToken, workPath, activeCwdSubdir)");
    expect(source).toContain("resolveTerminalSvgCandidate(selected, workPath, activeCwdSubdir)");
    expect(source).toContain('data-testid="terminal-ctx-svg-preview"');
    expect(source).toContain('data-testid="terminal-ctx-svg-split"');
    expect(source).toContain('data-testid="terminal-ctx-svg-code"');
    // Snapshot the Svelte 5 `{@const}` target before `closeContextMenu` clears `$state`
    expect(source).toContain("const target = svgTarget;");
    expect(source).toContain('openContextSvg(target, "preview"); }, { focusTerminal: false }');
    expect(source).toContain('openContextSvg(target, "split"); }, { focusTerminal: false }');
    expect(source).toContain('openContextSvg(target, "code"); }, { focusTerminal: false }');
    expect(source).toContain("requestSvgViewMode(workPath, target.path, mode, Date.now(), target.fallbackPath)");
  });
});

describe("TerminalSession cross-repo, external, and directory links", () => {
  const missing = (canonicalPath: string, folderPath: string | null = null): ResolvedPathTarget => ({
    exists: false,
    targetKind: "missing",
    canonicalPath,
    folderPath,
    fileName: null,
    gitRoot: null,
    relativeToGitRoot: null,
  });

  const foundFile = (
    canonicalPath: string,
    folderPath: string,
    fileName: string,
    gitRoot: string | null = null,
    relativeToGitRoot: string | null = null,
  ): ResolvedPathTarget => ({
    exists: true,
    targetKind: "file",
    canonicalPath,
    folderPath,
    fileName,
    gitRoot,
    relativeToGitRoot,
  });

  it("tracks full OSC 7 absolute CWD and passes cross-repo/external options to resolveLinkAction", () => {
    expect(source).toContain("let activeOsc7Path = $state<string | null>(null);");
    expect(source).toContain("activeOsc7Path = oscPath;");
    expect(source).toContain("allowExternalPaths: true,");
    expect(source).toContain("openRepoPaths: get(repoStore).openTabs.map((t) => t.path).filter(Boolean),");
    expect(source).toContain("cwdPath: activeOsc7Path,");
    expect(source).toContain("resolveLinkAction(text, workPath, activeCwdSubdir, opts)");
    expect(source).toContain("resolveLinkAction(text, workPath, null, opts)");
  });

  it("probes disk before opening splits, guards concurrent clicks, and dispatches directories, cross-repo files, and non-git folders", () => {
    const activateBody = source.slice(
      source.indexOf("async function activateLink("),
      source.indexOf("function opensInBrowserSession("),
    );
    expect(activateBody).toContain("const activationSeq = ++linkActivationSeq;");
    expect(activateBody).toContain("probeTerminalLinkTarget(resolved,");
    expect(activateBody).toContain("probe: resolvePathTarget,");
    expect(activateBody).toContain("Path not found: ${displayTarget}");
    expect(activateBody).toContain('if (probe.targetKind === "directory")');
    expect(activateBody).toContain("onRevealDirectory(relDir)");
    expect(activateBody).toContain("requestTreeReveal(relDir)");
    expect(activateBody).toContain("repoStore.openRepo(probe.gitRoot)");
    expect(activateBody).toContain('invoke<TrustPreview>("cmd_repository_trust"');
    expect(activateBody).toContain("isAdmitted(preview)");
    expect(activateBody).toContain("const listing = await listFolderFiles(probe.folderPath);");
    expect(activateBody).toContain("folderMode: true,");
    expect(activateBody).toContain("openInBrowseFolderCodeView(");
    const browseHelper = source.slice(
      source.indexOf("function openInBrowseFolderCodeView("),
      source.indexOf("async function activateLink("),
    );
    expect(browseHelper).toContain("repoStore.selectFilePath(null);");
    expect(browseHelper).toContain("setExplorerBrowseFolder({");
    // Clearing stale non-git browse mode before revealing/opening any Git repo file or directory
    const sessionCodeHelper = source.slice(
      source.indexOf("async function openInSessionCodeView("),
      source.indexOf("async function openInExternalRepoCodeView("),
    );
    const externalCodeHelper = source.slice(
      source.indexOf("async function openInExternalRepoCodeView("),
      source.indexOf("function openInBrowseFolderCodeView("),
    );
    expect(sessionCodeHelper).toContain("clearExplorerBrowseFolder();");
    expect(externalCodeHelper).toContain("clearExplorerBrowseFolder();");
    expect(activateBody.match(/clearExplorerBrowseFolder\(\);/g)?.length).toBeGreaterThanOrEqual(2);
  });

  it("probes primary base, fallbackPath, activeOsc7Path, and open sibling repos (capped) before reporting missing", async () => {
    const calls: Array<{ path: string; baseDir: string | null | undefined }> = [];
    const hit = foundFile(
      "/Users/someone/Code/devtools/DevCouncil/rust/devmap-cli/src/main.rs",
      "/Users/someone/Code/devtools/DevCouncil/rust/devmap-cli/src",
      "main.rs",
      "/Users/someone/Code/devtools/DevCouncil",
      "rust/devmap-cli/src/main.rs",
    );

    const res = await probeTerminalLinkTarget(
      {
        kind: "file",
        path: "packages/sub/rust/devmap-cli/src/main.rs",
        fallbackPath: "rust/devmap-cli/src/main.rs",
        line: 42,
        column: null,
      },
      {
        workPath: "/Users/someone/Code/devtools/GitPulse",
        activeOsc7Path: "/Users/someone/Code/devtools/Manvi",
        openRepoPaths: [
          "/Users/someone/Code/devtools/GitPulse",
          "/Users/someone/Code/devtools/BrokenRepo",
          "/Users/someone/Code/devtools/DevCouncil",
        ],
        pathOpts: { caseInsensitive: true },
        probe: async (path, baseDir) => {
          calls.push({ path, baseDir });
          if (baseDir === "/Users/someone/Code/devtools/BrokenRepo") {
            throw new Error("permission denied");
          }
          if (
            baseDir === "/Users/someone/Code/devtools/DevCouncil" &&
            path === "rust/devmap-cli/src/main.rs"
          ) {
            return hit;
          }
          return missing(`${baseDir}/${path}`, baseDir ?? null);
        },
      },
    );

    expect(res.target).toEqual(hit);
    expect(res.error).toBeNull();
    expect(calls).toEqual([
      { path: "packages/sub/rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/GitPulse" },
      { path: "rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/GitPulse" },
      { path: "packages/sub/rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/Manvi" },
      { path: "rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/Manvi" },
      { path: "packages/sub/rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/BrokenRepo" },
      { path: "rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/BrokenRepo" },
      { path: "packages/sub/rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/DevCouncil" },
      { path: "rust/devmap-cli/src/main.rs", baseDir: "/Users/someone/Code/devtools/DevCouncil" },
    ]);
  });

  it("probes external paths against activeOsc7Path ?? workPath and preserves nearest ancestor when missing", async () => {
    const calls: Array<{ path: string; baseDir: string | null | undefined }> = [];
    const missed = missing(
      "/Users/someone/Code/content/shorts/111-how-i-build/NOPE.md",
      "/Users/someone/Code/content/shorts/111-how-i-build",
    );
    const res = await probeTerminalLinkTarget(
      {
        kind: "external",
        rawPath: "/Users/someone/Code/content/shorts/111-how-i-build/NOPE.md",
        line: null,
        column: null,
      },
      {
        workPath: "/Users/someone/Code/devtools/GitPulse",
        activeOsc7Path: "/Users/someone/Code/devtools/DevCouncil",
        openRepoPaths: [],
        pathOpts: { caseInsensitive: true },
        probe: async (path, baseDir) => {
          calls.push({ path, baseDir });
          return missed;
        },
      },
    );

    expect(calls).toEqual([
      {
        path: "/Users/someone/Code/content/shorts/111-how-i-build/NOPE.md",
        baseDir: "/Users/someone/Code/devtools/DevCouncil",
      },
    ]);
    expect(res.target).toEqual(missed);
    expect(res.target?.exists).toBe(false);
    expect(res.target?.folderPath).toBe("/Users/someone/Code/content/shorts/111-how-i-build");
  });

  it("caps cross-repo fallback probes and stops immediately when superseded by a newer click", async () => {
    const manyRepos = Array.from({ length: MAX_CROSS_REPO_PROBES + 5 }, (_, i) => `/repos/r${i}`);
    let count = 0;
    const capped = await probeTerminalLinkTarget(
      { kind: "file", path: "src/missing.ts", line: null, column: null },
      {
        workPath: "/repos/main",
        activeOsc7Path: null,
        openRepoPaths: manyRepos,
        pathOpts: { caseInsensitive: false },
        probe: async (path, baseDir) => {
          count += 1;
          return missing(`${baseDir}/${path}`, baseDir ?? null);
        },
      },
    );
    expect(capped.target?.exists).toBe(false);
    expect(count).toBe(1 + MAX_CROSS_REPO_PROBES);

    let live = true;
    let callsAfterCancel = 0;
    const cancelled = await probeTerminalLinkTarget(
      { kind: "file", path: "src/missing.ts", line: null, column: null },
      {
        workPath: "/repos/main",
        activeOsc7Path: "/repos/other",
        openRepoPaths: ["/repos/a", "/repos/b"],
        pathOpts: { caseInsensitive: false },
        isCurrent: () => live,
        probe: async (path, baseDir) => {
          callsAfterCancel += 1;
          live = false;
          return missing(`${baseDir}/${path}`, baseDir ?? null);
        },
      },
    );
    expect(callsAfterCancel).toBe(1);
    expect(cancelled.target).toBeNull();
  });

  it("formats rich hover tooltips for current repo, cross-repo, repo root, external paths, and refusals", () => {
    expect(
      formatTerminalLinkTitle(
        { kind: "file", path: "src/app.ts", line: 12, column: 4 },
        { os: "macos", canSplit: true },
      ),
    ).toBe("Open src/app.ts (line 12, column 4) beside terminal (⌘-click for Code view)");

    expect(
      formatTerminalLinkTitle(
        {
          kind: "file",
          path: "rust/devmap-cli/src/main.rs",
          line: 88,
          column: null,
          repoPath: "/Users/someone/Code/devtools/DevCouncil",
        },
        { os: "macos", canSplit: true },
      ),
    ).toBe("Open rust/devmap-cli/src/main.rs in DevCouncil (line 88) beside terminal (⌘-click to open repo)");

    expect(
      formatTerminalLinkTitle(
        {
          kind: "external",
          rawPath: "/Users/someone/Code/devtools/GitPulse",
          line: null,
          column: null,
          repoPath: "/Users/someone/Code/devtools/GitPulse",
          repoRelativePath: "",
        },
        { os: "macos", canSplit: true },
      ),
    ).toBe("Open GitPulse in Explorer");

    expect(
      formatTerminalLinkTitle(
        {
          kind: "external",
          rawPath: "/Users/someone/Code/content/shorts/111-how-i-build/SHORTS.md",
          line: 5,
          column: null,
        },
        { os: "linux", canSplit: true },
      ),
    ).toBe(
      "Open /Users/someone/Code/content/shorts/111-how-i-build/SHORTS.md (line 5) beside terminal (Ctrl+click for Code view)",
    );

    expect(
      formatTerminalLinkTitle(
        { kind: "external", rawPath: "/tmp/demo/index.html", line: null, column: null },
        { os: "macos", canSplit: true },
      ),
    ).toBe("Preview /tmp/demo/index.html beside terminal (⌘-click for Code view)");

    expect(
      formatTerminalLinkTitle(
        { kind: "refused", reason: "/etc/passwd is a protected system path." },
        { os: "macos", canSplit: true },
      ),
    ).toBe("/etc/passwd is a protected system path.");
  });
});

describe("TerminalSession context-menu paste", () => {
  const start = source.indexOf("async function pasteFromContextMenu()");
  const body = source.slice(start, source.indexOf("export async function exportOutput()", start));

  it("takes the confirm-guarded paste path, not the app's own insert", async () => {
    expect(start).toBeGreaterThan(-1);
    expect(body).toContain("guardedPaste(read.text, current);");
    expect(body).not.toContain("insertText(");
    expect(body).not.toContain("insertChecked(");
    // The one guarded path is the DOM paste event's, shared rather than copied.
    expect(source).toContain("guardedPaste = pastePlainText;");
    expect(source.match(/planPaste\(/g)).toHaveLength(1);

    // What the insert path does with the same clipboard text: it refuses one
    // line carrying ESC and ^C, and several lines for a shell outside
    // bracketed paste, without a word. The paste path asks instead.
    const { planInsert, planPaste } = await import("../terminal/pasteGuard");
    const controls = "echo hi\x1b[2J\x03";
    expect(planInsert(controls, { bracketed: true, shell: true }).kind).toBe("refuse");
    expect(planPaste(controls, true).question?.title).toBe("Paste text with control characters?");
    const lines = "make clean\nmake install";
    expect(planInsert(lines, { bracketed: false, shell: true }).kind).toBe("refuse");
    expect(planPaste(lines, false).question?.title).toBe("Paste 2 lines?");
  });

  it("says why nothing was pasted instead of doing nothing", () => {
    expect(body).toContain('if (disposed || exited) warning = "That session has ended.";');
    expect(body).toContain('else if (!current || !guardedPaste) warning = "That session is not ready for input yet.";');
    expect(body).toContain("Clipboard paste is unavailable in this environment.");
    expect(body).toContain("Couldn't read clipboard for paste.");
  });
});

describe("TerminalSession keyboard copy mode", () => {
  it("takes input before anything that writes to the program", () => {
    const capture = source.slice(source.indexOf("const onEraseCapture"));
    const taken = capture.indexOf("captureCopyModeInput(event);");
    expect(taken).toBeGreaterThan(0);
    for (const writer of ["webkit229ChordEvent(event)", "macLineEditing(", "eraseGuard.decide("]) {
      expect(taken).toBeLessThan(capture.indexOf(writer));
    }
    expect(source).toContain("if (copyMode.active) return false;\n      if (event.type !== \"keydown\") return true;");
    expect(source).toContain("export function toggleCopyMode(): boolean");
  });

  it("loads the rows before it copies them, on the screen shown", () => {
    const yank = source.slice(source.indexOf("async function yankCopyMode"), source.indexOf("function copyModeKey"));
    expect(yank).toContain('await rowsReady(range.startRow, range.endRow + 1, "active");');
    expect(yank.indexOf("rowsReady(")).toBeLessThan(yank.indexOf("extractCopyModeText("));
  });
});

describe("TerminalSession live-setting effects", () => {
  it("re-run only when their own setting changes, not on every interfaceStore publish", () => {
    // Every open terminal runs these; a bare `$interfaceStore.x` read inside
    // one tracks the whole store, which publishes a fresh object per write.
    for (const effect of source.split("$effect(").slice(1)) {
      const body = effect.slice(0, effect.indexOf("\n  });\n"));
      // The ended-buffer release reads the store untracked, inside untrack().
      const tracked = body.includes("untrack(") ? body.slice(0, body.indexOf("untrack(")) : body;
      expect(tracked).not.toMatch(/\$interfaceStore\b/);
    }
    expect(source).toContain("const scrollbackSetting = $derived(terminalScrollbackFor({ launcher, taskRunId }, $interfaceStore));");
    expect(source).toContain("const optionAsMetaSetting = $derived($interfaceStore.terminalOptionAsMeta);");
  });
});
