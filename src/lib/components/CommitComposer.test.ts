// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeAll, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CommitComposer from "./CommitComposer.svelte";
import CommitOptionsPopover from "./CommitOptionsPopover.svelte";
import { preloadMountForTests } from "./LazyMount.svelte";
import { loadAgentCommitMenu } from "./lazyLoaders";
import { functionBody } from "../stores/sourceScan";

beforeAll(() => preloadMountForTests(loadAgentCommitMenu));

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "CommitComposer.svelte"),
  "utf8",
);

/** The options panel as it opens: nothing chosen, no agent session running. */
function renderOptions(overrides: Record<string, unknown> = {}): string {
  const noop = () => {};
  return render(CommitOptionsPopover, {
    props: {
      id: "options",
      anchor: null,
      skipHooks: false,
      signOff: false,
      signing: "git",
      attribution: { context: null, selectedSession: null, ambiguous: false, candidates: [] },
      chips: "",
      onSkipHooks: noop,
      onSignOff: noop,
      onSigning: noop,
      onSession: noop,
      onClose: noop,
      ...overrides,
    },
  }).body;
}

describe("CommitComposer", () => {
  it("keeps the rare options behind one button and out of the resting composer", () => {
    const { body } = render(CommitComposer);
    expect(body).toContain('aria-label="Commit options"');
    expect(body).toMatch(/<button[^>]*aria-expanded="false"[^>]*aria-haspopup="dialog"[^>]*aria-label="Commit options"/);
    expect(body).not.toContain("<select");
    for (const label of ["Skip hooks", "Sign off", "Unattributed"]) expect(body).not.toContain(label);
    expect(body.match(/<input[^>]*type="checkbox"/g)).toHaveLength(2);
    // Nothing chosen, so no chip row either.
    expect(body).not.toContain('data-testid="commit-active-options"');
  });

  it("names every option in effect beside Commit, since the panel that set it is closed", () => {
    expect(source).toContain('{#if skipHooks || signOff || signing !== "git" || sessionChip}');
    const row = source.slice(source.indexOf('data-testid="commit-active-options"'), source.indexOf("<!-- The two toggles"));
    for (const id of ["skip-hooks-badge", "sign-off-chip", "signing-chip", "commit-session-chip"]) expect(row).toContain(id);
    const scope = source.slice(source.indexOf("const tabScope = repoScope("), source.indexOf("async function generateMessage()"));
    expect(scope).toContain("optionsOpen = false;");
  });

  it("renders the include-unstaged option and staged-only commit by default", () => {
    const { body } = render(CommitComposer);
    expect(body).toContain("Include unstaged");
    expect(body).toContain('aria-label="Include unstaged files in this commit"');
    expect(body).toContain("Amend");
    expect(body).toContain("Commit (0)");
    expect(body).not.toContain("Commit all");
  });

  it("names the message box and ties its chords to it for assistive tech", () => {
    const { body } = render(CommitComposer);
    const textarea = body.match(/<textarea[^>]*>/)?.[0] ?? "";
    expect(textarea).toContain('aria-label="Commit message"');
    const describedBy = textarea.match(/aria-describedby="([^"]+)"/)?.[1] ?? "";
    expect(describedBy).toMatch(/commit-message-keys$/);
    const hint = body.match(new RegExp(`<span id="${describedBy}"[^>]*>([^<]*)</span>`));
    expect(hint?.[0]).toContain("sr-only");
    expect(hint?.[1]).toContain("Cmd/Ctrl Enter commits staged files.");
    expect(hint?.[1]).toContain("Cmd/Ctrl Shift Enter stages everything and commits.");
  });

  it("gives each composer its own hint id, so two mounted instances never collide", () => {
    // Svelte numbers instances within one render tree, so two separate SSR
    // renders can't show a clash; assert the id is derived, not a literal.
    expect(source).toContain("const instanceId = $props.id();");
    expect(source).toContain("`${instanceId}-commit-message-keys`");
    // The chords describe the box in every state; an amend note only joins them.
    expect(source).toContain("aria-describedby={describedBy}");
    const start = source.indexOf("const describedBy = $derived(");
    const branches = source.slice(start, source.indexOf("\n  );", start)).match(/^\s+[?:] [`k].*$/gm) ?? [];
    expect(branches).toHaveLength(3);
    for (const branch of branches) expect(branch).toMatch(/(?:\$\{keysId\} |: keysId,)/);
    expect(source).toContain("<span id={keysId}");
    expect(source).not.toContain('id="commit-message-keys"');
    expect(source).not.toContain('aria-describedby="commit-message-keys"');
  });

  it("announces an AI-generation error but leaves the commit error to the toast", () => {
    const ai = source.slice(source.indexOf("{#if aiError}"));
    expect(ai.slice(0, ai.indexOf("{/if}"))).toContain('<div role="alert"');
    const commit = source.slice(source.indexOf("{:else if commitError}"));
    expect(commit.slice(0, commit.indexOf("{:else if lastVerdict}"))).not.toContain("role=");
    // The secret scan's refusal is a commit error too, so the toast already says it.
    const refusal = source.slice(source.indexOf("<div data-secret-scan-blocked"));
    expect(refusal.slice(0, refusal.indexOf(">"))).not.toContain("role=");
  });

  it("returns focus to the message box when the identity prompt goes away", () => {
    expect(source).toContain("bind:this={messageEl}");
    const fn = source.slice(source.indexOf("async function focusMessage()"));
    const body = fn.slice(0, fn.indexOf("\n  }"));
    expect(body).toContain("await tick();");
    expect(body).toContain("messageEl?.focus(");
    const prompt = source.slice(source.indexOf("<IdentityPrompt"), source.indexOf("{:else if commitError}"));
    expect(prompt.match(/void focusMessage\(\)/g)).toHaveLength(2);
    expect(prompt.indexOf("onSaved")).toBeLessThan(prompt.indexOf("void focusMessage()"));
    expect(prompt.indexOf("onDismiss")).toBeLessThan(prompt.lastIndexOf("void focusMessage()"));
  });

  // Rendered in harness/repo-churn.html: the default commit takes the staged
  // files only ("Commit (1)"); an empty message cannot commit; Cmd/Ctrl+Enter
  // commits the staged files without amending; Shift adds the unstaged files
  // as a quick commit; Include unstaged names "Commit all" and counts both;
  // a conflict disables Commit and the chord sends nothing.
  it("passes the amend, skip-hooks, and session attribution choices through the staged-only commit", () => {
    // The fixture never amends.
    expect(source).toContain("repoStore.commit(message, isAmending, shown, skipHooks, sessionContext, null, options)");
  });

  it("lets only the secret-scan refusal's own button commit past the scan", () => {
    const branch = source.slice(
      source.indexOf('{#if commitError?.kind === "secret_scan_blocked"}'),
      source.indexOf('{:else if commitError?.kind === "identity_missing"}'),
    );
    expect(branch).toContain("Commit anyway");
    expect(branch).toContain("handleCommit(lastAttemptQuick, shown)");
    // Every other call leaves the override at its default, null.
    const calls = source.match(/handleCommit\([^)]*\)/g) ?? [];
    const overriding = calls.filter((call) => /,\s*shown\)$/.test(call));
    expect(overriding).toEqual(["handleCommit(lastAttemptQuick, shown)"]);
    // And it hands back what this refusal showed, not a bare "yes".
    expect(source).toContain("shown: shownFindings(outcome.cause),");
    // It repeats the attempt the scan refused: commit-all stays commit-all.
    expect(source).toContain("lastAttemptQuick = useQuick;");
    expect(source).toContain("repoStore.quickCommit(message, shown, skipHooks, sessionContext, options)");
  });

  it("starts no second commit while one runs in this repository, by button or by keyboard", () => {
    expect(source).toMatch(/commitRunning = \$derived\(\s*isCommitting \|\|[^;]*\$mutationActivity\[\$currentRepoPath\]\?\.includes\("commit"\)/);
    const disabled = source.slice(source.indexOf("let commitDisabled"), source.indexOf("let commitTitle"));
    expect(disabled).toContain("commitRunning ||");
    const handler = functionBody(source, "handleCommit");
    expect(handler.indexOf("if (commitRunning) return;")).toBeGreaterThan(-1);
    expect(handler.indexOf("if (commitRunning) return;")).toBeLessThan(handler.indexOf("isCommitting = true;"));
    // The shortcut must not flip "include unstaged" on for a commit it does not start.
    const keys = functionBody(source, "onMessageKeydown");
    expect(keys.indexOf("if (commitRunning) return;")).toBeGreaterThan(-1);
    expect(keys.indexOf("if (commitRunning) return;")).toBeLessThan(keys.indexOf("includeUnstaged = true;"));
  });

  it("renders the commit session attribution picker and forwards selection changes to repoStore", () => {
    const body = renderOptions();
    expect(body).toContain('data-testid="commit-session-picker"');
    expect(body).toContain('aria-label="Commit session attribution"');
    expect(body).toContain("Unattributed");
    expect(source).toContain("repoStore.setSelectedCommitSession");
    expect(source).toContain("resolveCommitSession(selectedCommitSession, $terminalSessions, $currentRepoPath)");
    expect(source).toContain("repoStore.commit(message, false, shown, skipHooks, sessionContext, targetOpts, options)");
  });
  it("leaves an IME composition's Enter to the composition", () => {
    expect(source).toContain("isImeComposition");
  });
  it("previews staged edits via the shared codeintel preview store", () => {
    expect(source).toContain("previewStore.refresh");
    expect(source).toContain("What this commit breaks");
    expect(source).toContain("parse=");
    expect(source).toContain("bodies not compared=");
    expect(source).toContain("walk incomplete:");
    expect(source).toContain("tooltipWalkIncomplete");
    expect(source).toContain('data-testid="commit-preview-breaks"');
  });

  it("depends on the staged-path key, not the statuses array identity", () => {
    expect(source).toMatch(/import\s*\{[^}]*\buntrack\b[^}]*\}\s*from\s*"svelte"/);
    const start = source.indexOf("let previewPathsKey");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, source.indexOf("A3: blast radius"));
    expect(effect).toContain("void previewPathsKey");
    expect(effect).toContain("untrack(() => {");
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(
      effect.indexOf("previewStore.refresh"),
    );
  });

  it("composes staged blast radius with layered impact (no min_rung)", () => {
    expect(source).toContain("getImpactLayeredMany");
    expect(source).toContain("cancelCodeintelQuery");
    expect(source).toContain("newCodeintelCancelToken");
    expect(source).toContain("BlastRadiusPanel");
    expect(source).not.toContain("minRung");
  });

  it("caps staged blast fan-out and reports omitted seeds", () => {
    expect(source).toContain("capFanout");
    expect(source).toContain("omittedLayeredImpact");
  });

  it("summarizes each previewed file instead of printing the report struct", () => {
    // The rail already derived a verdict per file from markerForHonesty; this
    // panel re-rendered the raw fields beside it, so the two surfaces could
    // describe the same preview differently. One owner, both callers.
    expect(source).toContain("markerForHonesty(file)");
    expect(source).toContain("fileGlance(file)");
    // The telemetry is kept, but behind a disclosure rather than above the
    // finding it was meant to support.
    const summaryRegion = source.slice(0, source.indexOf("Preview details"));
    expect(summaryRegion).not.toContain("bodies not compared=");
    expect(source).toContain("bodies not compared=");
    expect(source).toContain("<details");
  });

  it("keeps each commit toggle's label on one line", () => {
    // "Include unstaged" broke across two lines inside its own label at
    // sidebar width and took the commit button's row height with it. Each
    // control refuses to wrap; the ROW wraps when it genuinely cannot fit.
    const footer = source.slice(source.indexOf("<!-- The two toggles"));
    expect(footer.length).toBeGreaterThan(0);
    expect(footer).toContain("flex-wrap");
    expect((footer.match(/whitespace-nowrap/g) ?? []).length).toBeGreaterThanOrEqual(3);
  });

  it("merges Ask agent into one full-width commit split button", () => {
    // The composer used to draw a separate "Ask agent" pill beside Commit,
    // which wrapped the footer onto a second row at sidebar width. One split
    // control now holds Commit and an icon-only sparkle that opens the same
    // dialog; the words are the sparkle's accessible name, not a second label.
    const { body } = render(CommitComposer);
    expect(body).not.toMatch(/>\s*Ask agent\s*</);
    expect(body).not.toContain(">Ask Agent<");
    // The old trigger's visible label, in either casing, is gone from the footer.
    expect(body).not.toContain("Ask Agent to Commit");
    expect(body).not.toContain("Ask agent to commit");

    const splitAt = body.indexOf("data-commit-split");
    const menuAt = body.indexOf("data-agent-commit-menu");
    const sparkAt = body.indexOf('aria-label="Ask agent"');
    expect(splitAt).toBeGreaterThan(-1);
    expect(menuAt).toBeGreaterThan(splitAt);
    expect(sparkAt).toBeGreaterThan(menuAt);

    // The group used to be an inline-flex shrink wrap, only as wide as
    // "Commit (0)" plus the sparkle. It now uses the message box's w-full.
    const groupTag = body.slice(body.lastIndexOf("<div", splitAt), body.indexOf(">", splitAt) + 1);
    expect(groupTag).toContain("w-full");
    expect(groupTag).toContain('role="group"');
    expect(groupTag).not.toContain("inline-flex");
    expect(body.match(/<textarea\b[^>]*>/)?.[0] ?? "").toContain("w-full");

    const split = body.slice(splitAt, sparkAt);
    expect(split).toContain("data-commit-split-divider");
    const commitButton = split.match(/<button\b[^>]*>[\s\S]*?Commit \(0\)[\s\S]*?<\/button>/)?.[0] ?? "";
    expect(commitButton).toContain("flex-1");
    expect(commitButton).toContain("justify-center");
    expect(commitButton).not.toContain("shrink-0");
    expect(commitButton).toContain("disabled");
    // A clean tree says why Commit is off, in the agent menu's own words.
    expect(commitButton).toContain("No uncommitted changes to commit.");
    // The sparkle keeps a fixed width beside the stretching Commit.
    expect(split).toContain("shrink-0");

    const sparkleButton = body.slice(
      body.lastIndexOf("<button", sparkAt),
      body.indexOf("</button>", sparkAt) + "</button>".length,
    );
    expect(sparkleButton).toContain('aria-haspopup="dialog"');
    expect(sparkleButton).not.toContain("justify-center");
    expect(sparkleButton).toContain("disabled");
    expect(sparkleButton).toContain("<svg");
    expect(sparkleButton).not.toMatch(/>\s*Ask agent\s*</i);

    const footer = source.slice(source.indexOf("<!-- The two toggles"));
    expect(footer).toContain("void handleCommit()");
    expect(footer).toContain("load={loadAgentCommitMenu}");
    expect(footer).toMatch(/props=\{\{[^}]*segment:\s*true/);
    expect(footer).not.toContain("compact={true}");

    const menuSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "AgentCommitMenu.svelte"),
      "utf8",
    );
    const segmentStart = menuSource.indexOf("{#if segment}");
    const segmentEnd = menuSource.indexOf("{:else if compact}");
    expect(segmentStart).toBeGreaterThan(-1);
    expect(segmentEnd).toBeGreaterThan(segmentStart);
    const segment = menuSource.slice(segmentStart, segmentEnd);
    expect(segment).toContain("onclick={toggle}");
    expect(segment).toContain('aria-haspopup="dialog"');
    expect(segment).toContain('aria-label="Ask agent"');
    expect(segment).not.toMatch(/>\s*Ask agent\s*</i);
  });

  it("writes a commit message without waiting for a loopback model", () => {
    // The patch is classified in the app. A missing model server is not a
    // reason to leave the composer blank, and Apple Intelligence is only the
    // subject when no loopback model is selected.
    const button = source.slice(source.indexOf("onclick={generateMessage}"));
    expect(button.startsWith("onclick={generateMessage}")).toBe(true);
    expect(button.slice(0, 400)).not.toContain("!aiReady");
    expect(button).toContain("appleReady(apple)");
    expect(button).toContain("No model is running");
  });

  it("keeps the impact harness's stand-in commit footer in step with this one", () => {
    // harness/impact.html measures that footer's geometry against a copy.
    const host = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../../../harness/ImpactHost.svelte"),
      "utf8",
    );
    const standIn = host.slice(host.indexOf("data-impact-commit-footer"));
    expect(standIn).toContain("flex-wrap");
    expect(standIn).toContain("whitespace-nowrap");
    for (const label of ["Amend", "Include unstaged"]) {
      expect(standIn, `stand-in footer is missing ${label}`).toContain(label);
    }
  });


  /**
   * `$repoStore.currentPath` read in an effect tracks the whole store, and the
   * store publishes a fresh object on every draft keystroke — so each key
   * typed cancelled the staged blast-radius query and issued it again. The
   * effects read a derived repository path, which compares by value.
   */
  it("re-runs the preview and blast-radius effects on repo or staged-key change, not per keystroke", () => {
    expect(source).toMatch(/import \{ currentRepoPath, repoStore \} from "\.\.\/stores\/repoStore";/);
    const region = source.slice(
      source.indexOf("// The effects below key on the shared repository path"),
      source.indexOf("$effect(() => () => blastGuard?.cancel());"),
    );
    const effects = region.split("$effect(() => {").slice(1);
    expect(effects).toHaveLength(2);
    for (const effect of effects) {
      expect(effect).toContain("const repo = $currentRepoPath;");
      expect(effect).toContain("void previewPathsKey;");
      expect(effect).not.toContain("$repoStore");
    }
    expect(effects[1]).toContain("getImpactLayeredMany(repo");
  });

  it("allows empty messages when amending or targeting fixup/squash and guards trailer-only amend drafts", () => {
    expect(source).toContain("(!commitMessage.trim() && !isAmending && commitTarget === null)");
    expect(source).toContain("if (!message && !isAmending && activeTarget === null) return;");
    expect(source).toContain("isTrailerOnlyAmend");
    expect(source).toContain("Keep existing message (<code");
    expect(source).toContain('data-testid="amend-no-edit-hint"');
    expect(source).toContain('data-testid="amend-trailer-only-warning"');
  });

  it("renders a dismissible fixup/squash target banner, disables Amend and Include unstaged while active, and clears on commit or tab switch", () => {
    expect(source).toContain('data-testid="commit-target-banner"');
    expect(source).toContain('data-testid="commit-target-dismiss"');
    expect(source).toContain("disabled={commitTarget !== null}");
    expect(source).toContain("disabled={isAmending || commitTarget !== null}");
    expect(source).toContain("repoStore.setCommitTarget(null)");
    expect(source).toContain("{ fixupTarget: activeTarget.commitId }");
    expect(source).toContain("{ squashTarget: activeTarget.commitId }");
  });

  it("supports fixup-amend and fixup-reword targets with message requirements and empty-index reword bypass", () => {
    expect(source).toContain('commitTarget?.kind === "fixup-amend" || commitTarget?.kind === "fixup-reword"');
    expect(source).toContain('commitTarget?.kind === "fixup-reword"');
    expect(source).toContain("!targetAllowsEmptyIndex");
    expect(source).toContain('(!commitMessage.trim() && targetRequiresMessage)');
    expect(source).toContain('activeTarget?.kind !== "fixup-reword"');
    expect(source).toContain('{ fixupTarget: activeTarget.commitId, fixupMode: "amend" as const }');
    expect(source).toContain('{ fixupTarget: activeTarget.commitId, fixupMode: "reword" as const }');
  });

  it("renders a non-sticky Skip hooks toggle with a --no-verify warning badge and resets on success or repo switch", () => {
    const { body } = render(CommitComposer);
    expect(renderOptions()).toContain("Skip hooks");
    expect(renderOptions()).toContain('aria-label="Skip Git hooks (--no-verify)"');
    expect(body).not.toContain('data-testid="skip-hooks-badge"');

    expect(source).toContain("let skipHooks = $state(false);");
    // Warn-toned: the `true` before the test id.
    expect(source).toMatch(/optionChip\("--no-verify",[^\n]*, true, "skip-hooks-badge"\)/);

    const tabScopeBlock = source.slice(
      source.indexOf("const tabScope = repoScope("),
      source.indexOf("async function generateMessage()"),
    );
    expect(tabScopeBlock).toContain("skipHooks = false;");

    const finishCommitBlock = source.slice(
      source.indexOf("async function finishCommit("),
      source.indexOf("async function handleCommit("),
    );
    const errorBranchEnd = finishCommitBlock.indexOf("return;");
    expect(finishCommitBlock.indexOf("skipHooks = false;")).toBeGreaterThan(errorBranchEnd);
  });

  it("offers sign-off and a signing choice that both start as Git is configured", () => {
    const body = renderOptions();
    const signOff = body.match(/<input[^>]*aria-label="Add a Signed-off-by trailer \(--signoff\)"[^>]*>/)?.[0];
    expect(signOff).toBeDefined();
    expect(signOff).not.toContain(" checked");
    expect(body).toContain('aria-label="Commit signing"');
    expect(body).toMatch(/<option value="git" selected[^>]*>Git default/);

    // Neither follows the person into another repository, and only the
    // per-commit choice ends with the commit.
    const scope = source.slice(
      source.indexOf("const tabScope = repoScope("),
      source.indexOf("async function generateMessage()"),
    );
    expect(scope).toContain("signOff = false;");
    expect(scope).toContain('signing = "git";');
    const finish = functionBody(source, "finishCommit");
    expect(finish).toContain('signing = "git";');
    expect(finish).not.toContain("signOff");
  });

  it("starts a new message from commit.template without tracking the draft", () => {
    const effect = source.slice(
      source.indexOf("const template = commitTemplate;"),
      source.indexOf("async function generateMessage()"),
    );
    // The draft is read inside untrack: tracked, clearing the box would refill it.
    expect(effect.indexOf("untrack(() => {")).toBeGreaterThan(-1);
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(effect.indexOf("commitMessage"));
    expect(effect).toContain("templateDraft(template, commitMessage, startsNewMessage)");
    expect(source).toContain("if (tabScope.isCurrent(epoch)) commitTemplate = text;");
    const scope = source.slice(
      source.indexOf("const tabScope = repoScope("),
      source.indexOf("repoStore.commitTemplate(repo)"),
    );
    expect(scope).toContain("commitTemplate = null;");
    expect(functionBody(source, "finishCommit")).toContain('commitDraft.set(commitTemplate ?? "");');
  });

  it("doesn't commit a template nobody edited, by button or by keyboard", () => {
    const disabled = source.slice(source.indexOf("let commitDisabled"), source.indexOf("let commitTitle"));
    expect(disabled).toContain("uneditedTemplate ||");
    const handler = functionBody(source, "handleCommit");
    expect(handler.indexOf("if (uneditedTemplate) return;")).toBeGreaterThan(-1);
    expect(handler.indexOf("if (uneditedTemplate) return;")).toBeLessThan(handler.indexOf("isCommitting = true;"));
  });

  it("renders a Co-authors picker trigger backed by recent repository authors and validated custom input", () => {
    const { body } = render(CommitComposer);
    expect(body).toContain("Co-authors");
    expect(body).toContain('data-testid="co-authors-toggle"');
    expect(source).toContain("loadCoAuthorsPopover");

    const popoverSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "CoAuthorsPopover.svelte"),
      "utf8",
    );
    expect(popoverSource).toContain("extractRecentCoAuthors($graphStore.commits)");
    expect(popoverSource).toContain("parseCoAuthorInput(customCoAuthor)");
    expect(popoverSource).toContain("appendCoAuthorTrailer(");
    expect(popoverSource).toContain('data-testid="co-authors-popover"');
    expect(popoverSource).toContain('data-testid="co-author-custom-input"');
  });
});
