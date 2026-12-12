import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { functionBody } from "../stores/sourceScan";
import { render } from "svelte/server";
import { compile } from "svelte/compiler";
import type { VisualCommitRow } from "../canvas/GraphRenderer";
import CommitRow from "./CommitRow.svelte";
import { interfaceStore } from "../stores/interfaceStore";
import { fetchRemoteImageBlobUrl, resetRemoteImagesForTests } from "../net/remoteImage";

// Profile pictures never load from GitHub in the webview: the bytes come
// through cmd_fetch_remote_image and the <img> is given a local blob: URL.
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string) =>
    cmd === "cmd_fetch_remote_image" ? { contentType: "image/png", dataBase64: "iVBORw0KGgo=" } : undefined,
  ),
}));

const source = readFileSync(new URL("./CommitRow.svelte", import.meta.url), "utf8");

/**
 * Keyboard/AT parity for the graph's connector attribution.
 *
 * The hover tooltip names where a closing branch merges; a commit row is
 * the accessible path, so the SAME relationship must be part of the row's
 * accessible content — pointer-only context is a gap, not a design.
 */

const row: VisualCommitRow = {
  id: "0123456789abcdef0123456789abcdef01234567",
  parent_ids: ["fedcba98"],
  summary: "Close out the feature branch",
  author_name: "Ada Lovelace",
  author_email: "ada@example.com",
  timestamp: 1_700_000_000,
  lane: 2,
  color_index: 3,
  active_lanes: [0, 2],
  active_lane_colors: [0, 3],
  connections: [
    { from_lane: 2, to_lane: 0, to_row_offset: 5, is_merge: false, color_index: 3 },
  ],
  is_merge: false,
  is_root: false,
};

describe("CommitRow accessible graph context", () => {
  it("announces the merge destination of a closing branch to assistive tech", () => {
    const { body } = render(CommitRow, {
      props: {
        row,
        mergeTarget: {
          id: "fedcba9876543210fedcba9876543210fedcba98",
          summary: "Land the feature on main",
        },
      },
    });
    const flat = body.replace(/\s+/g, " ");
    expect(flat).toContain("sr-only");
    expect(flat).toContain("Merges into fedcba9");
    expect(flat).toContain("Land the feature on main");
  });

  it("adds no merge text for commits that do not close into another branch", () => {
    const { body } = render(CommitRow, { props: { row, mergeTarget: null } });
    expect(body).not.toContain("Merges into");
  });

  it("renders sibling native buttons with no nested interactive controls", () => {
    const { body } = render(CommitRow, { props: { row } });
    expect(body).not.toContain('role="button"');
    const buttons = [...body.matchAll(/<button\b[\s\S]*?<\/button>/g)].map((m) => m[0]);
    expect(buttons).toHaveLength(2);
    for (const button of buttons) {
      expect(button).toContain('type="button"');
      // No interactive <button> nested inside another <button>.
      expect(button.match(/<button\b/g)).toHaveLength(1);
    }
    // Label-in-name (WCAG 2.5.3): the name starts with the visible short SHA;
    // the full SHA is carried by the description.
    expect(buttons[0]).toContain(`aria-label="${row.id.substring(0, 7)}, copy full SHA"`);
    expect(buttons[0]).toContain("aria-describedby=");
    expect(buttons[1]).toContain('aria-pressed="false"');
    expect(buttons[1]).toContain('aria-haspopup="menu"');
    expect(buttons[1]).toContain('aria-expanded="false"');
    expect(buttons[1]).toContain(row.summary);
  });

  it("lets native button activation handle Enter and Space", () => {
    const keydown = functionBody(source, "handleKeydown");
    expect(keydown).not.toContain('"Enter"');
    expect(keydown).not.toContain('" "');
  });

  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("opens the context menu through the standard keyboard context-menu keys", () => {
    expect(source).toContain('e.key === "ContextMenu"');
    expect(source).toContain('e.key === "F10"');
  });

  it("offers cherry-pick and revert (with and without committing) through shared commit actions", () => {
    expect(functionBody(source, "cherryPickHere")).toContain("await cherryPickCommit(row.id,");
    expect(functionBody(source, "cherryPickHere")).toContain("parentIds: row.parent_ids");
    expect(functionBody(source, "cherryPickHere")).toContain("noCommit");
    expect(functionBody(source, "revertHere")).toContain("await revertCommit(row.id,");
    expect(functionBody(source, "revertHere")).toContain("parentIds: row.parent_ids");
    expect(functionBody(source, "revertHere")).toContain("noCommit");
    expect(source).toContain("Cherry-pick onto current branch");
    expect(source).toContain("Cherry-pick without committing");
    expect(source).toContain("Revert this commit");
    expect(source).toContain("Revert without committing");
  });

  it("does not show copied feedback when the clipboard rejects the write", () => {
    const shaCopy = source.slice(source.indexOf("async function handleCopySha"), source.indexOf("function openContextMenu"));
    expect(shaCopy).toContain("if (!(await copyText(row.id)))");
    expect(shaCopy).toContain("toastStore.error");
    expect(source).toContain("if (await copyText(row.summary))");
  });
});

/**
 * The all-refs scope puts machine-written ref paths on rows. A real one in
 * this repository is 209 characters; drawn whole it stretches the row until
 * the commit summary is off-screen, so the chip folds it and keeps the whole
 * path in the title where nothing is lost.
 */
describe("CommitRow ref chips", () => {
  const longRef =
    "codex/turn-diffs/checkpoints/" +
    "146c832dd582d2f371d2d7f79aa5f0467658b5e962c28a281f2b46a1529f5c46/" +
    "3c0bd968060e6a19a71608ee26cc63d973b8dc4a8c31e9f95be0c2b68c219178/" +
    "1788535046539/ca796ac6-5927-4170-9a4b-ccadae440ddb";

  it("folds an enormous non-branch ref instead of drawing it whole", () => {
    const { body } = render(CommitRow, {
      props: { row, refs: [{ name: longRef, kind: "other" as const }] },
    });
    // The visible chip text is the folded form...
    expect(body).toContain("codex/turn-diffs/checkpoints/…</span>");
    // ...and the full path appears exactly once, inside the title, where it
    // costs no layout. Folded in the chip, complete on hover: nothing is
    // hidden, only wrapped up.
    expect(body.split(longRef)).toHaveLength(2);
    expect(body).toContain(`title="refs/${longRef} — outside`);
  });

  it("draws a non-branch ref as its own kind, never as a branch", () => {
    const { body } = render(CommitRow, {
      props: { row, refs: [{ name: "cmux/last-turn/abc", kind: "other" as const }] },
    });
    expect(body).toContain("outside branches, remotes and tags");
  });

  it("leaves ordinary branch and tag names whole", () => {
    const { body } = render(CommitRow, {
      props: {
        row,
        refs: [
          { name: "main", kind: "current-branch" as const },
          { name: "v1.2.0", kind: "tag" as const },
        ],
      },
    });
    expect(body).toContain("main");
    expect(body).toContain("v1.2.0");
    expect(body).not.toContain("…");
  });
});


/**
 * Ref chips hold their width and the summary gives way; a chip that does not
 * fit leaves the row whole and is counted by a "+N" chip (both measured in
 * the reflog browser harness). What SSR can pin is that nothing is capped:
 * before anything is measured, every ref is drawn and nothing claims a fold.
 */
describe("CommitRow ref strip", () => {
  it("draws every ref and no fold chip until a measurement says one left", () => {
    const names = ["one", "two", "three", "four", "five", "six"];
    const refs = names.map((name) => ({ name, kind: "local-branch" as const }));
    const { body } = render(CommitRow, { props: { row, refs } });
    for (const name of names) expect(body).toContain(`>${name}</span>`);
    expect(body).toContain("data-row-refs");
    expect(body).not.toContain("data-row-refs-hidden");
  });
});

describe("CommitRow timestamp style", () => {
  const at = (props: Record<string, unknown>) =>
    render(CommitRow, { props: { row, ...props } }).body;

  it("defaults to the relative form", () => {
    // 1_700_000_000 is well over a year back, so any real clock renders a
    // months-ago label; the assertion is on the shape, not on a fixed string.
    expect(at({})).toMatch(/\d+(m|h|d|mo) ago/);
  });

  it("renders a fixed-width calendar date when asked for the absolute form", () => {
    expect(at({ timestampStyle: "absolute" })).toMatch(/\d{4}-\d{2}-\d{2}/);
  });

  it("carries the other form in the title, so neither hides the other", () => {
    expect(at({ timestampStyle: "absolute" })).toMatch(/title="[^"]*ago"/);
    expect(at({ timestampStyle: "relative" })).toMatch(/title="[^"]*\d/);
  });

  it("widens the column for a date rather than truncating one", () => {
    // A clipped date is a wrong date. The relative column is sized for
    // "3d ago"; ten characters do not fit it.
    expect(at({ timestampStyle: "relative" })).toContain("w-16");
    expect(at({ timestampStyle: "absolute" })).toContain("w-[5.2rem]");
    expect(at({ timestampStyle: "absolute", density: "compact" })).toContain("w-[4.6rem]");
  });
});

describe("tag chips carry the tag's standing against the base", () => {
  it("shows the count of commits the base does not have", () => {
    const { body } = render(CommitRow, {
      props: {
        row,
        refs: [{ name: "retired/attempt", kind: "tag" as const, aheadOfBase: 16, comparedTo: "main" }],
      },
    });
    expect(body).toContain("+16");
    expect(body).toContain("16 commits not in main");
  });

  it("says so when the tag holds nothing the base lacks", () => {
    const { body } = render(CommitRow, {
      props: {
        row,
        refs: [{ name: "v1.2.3", kind: "tag" as const, aheadOfBase: 0, comparedTo: "main" }],
      },
    });
    // No chip for a release tag sitting on the base, but the hover still says why.
    expect(body).not.toContain("+0");
    expect(body).toContain("every commit is already in main");
  });

  it("claims nothing for a tag that was never measured", () => {
    // Past the tag-list cap, or one git could not compare. Absence of a
    // comparison must not render as a comparison that came back clean.
    const { body } = render(CommitRow, {
      props: { row, refs: [{ name: "unmeasured", kind: "tag" as const }] },
    });
    expect(body).toContain("unmeasured");
    expect(body).not.toContain("already in");
    expect(body).not.toMatch(/\+\d/);
  });
});

describe("CommitRow branch creation contract", () => {
  it("names its repository before the prompt, and toasts success only after an ok outcome", () => {
    // The row menu and the details pane share one owner for this, whose
    // ordering (target before prompt, toast after an ok outcome) is driven
    // behaviourally in branches/commitActions.test.ts.
    expect(functionBody(source, "createBranchHere")).toContain("await createBranchAt(row.id)");
    expect(functionBody(source, "resetHere")).toContain("await resetToCommit(row.id)");
    const actions = readFileSync(new URL("../branches/commitActions.ts", import.meta.url), "utf8");
    const create = functionBody(actions, "createBranchAt");
    expect(create.indexOf("repoStore.captureTarget()")).toBeGreaterThan(-1);
    expect(create.indexOf("repoStore.captureTarget()")).toBeLessThan(create.indexOf("await askText("));
    expect(create.indexOf("toastStore.success(")).toBeGreaterThan(create.indexOf("reportFailure(outcome,"));
  });
});

describe("CommitRow copy SHA control keyboard access", () => {
  it("reveals the hover-only copy icon on keyboard focus and names the button", () => {
    const start = source.indexOf("<!-- Short SHA with interactive Copy Button -->");
    const button = source.slice(start, source.indexOf("</button>", start));
    expect(button).toContain("group-hover/sha:opacity-100 group-focus-within/sha:opacity-100");
    expect(button).toContain('aria-label={accessibleName(shortSha, "copy full SHA")}');
    expect(button).toContain("aria-describedby={shaDescId}");
    // The title stays for pointer users.
    expect(button).toContain('title="Click to copy full SHA ({row.id})"');
  });

  it("answers hover and keyboard focus with an underline, never with translucent text", () => {
    const { body } = render(CommitRow, { props: { row } });
    const button = body.slice(body.indexOf("<button"), body.indexOf("</button>"));
    expect(button).toContain("hover:underline");
    expect(button).toContain("focus-visible:underline");
    expect(button).toMatch(/class="[^"]*\btext-accent\b/);
    expect(button).not.toMatch(/text-accent\/\d/);
  });

  it("renders the accessible name on the SHA button", () => {
    const { body } = render(CommitRow, { props: { row } });
    expect(body).toContain(`aria-label="${row.id.substring(0, 7)}, copy full SHA"`);
    expect(body).toContain(`Full SHA ${row.id}`);
  });

  it("enforces at least a 24px target height on the Copy full SHA button", () => {
    const { body } = render(CommitRow, { props: { row } });
    const button = body.slice(body.indexOf("<button"), body.indexOf("</button>"));
    expect(button).toMatch(/class="[^"]*\bmin-h-6\b/);
  });
});

describe("CommitRow GitHub profile picture", () => {
  const withPicture: VisualCommitRow = { ...row, author_email: "42+ada@users.noreply.github.com" };
  const REMOTE = "https://avatars.githubusercontent.com/u/42?s=64&v=4";
  // Opt-in (off by default), and primed the way a lookup would leave it.
  beforeEach(async () => {
    vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:test-avatar-42");
    vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    interfaceStore.setShowGithubAvatars(true);
    await fetchRemoteImageBlobUrl(REMOTE, "avatar");
  });
  afterEach(() => {
    resetRemoteImagesForTests();
    interfaceStore.reset();
    vi.restoreAllMocks();
  });

  it("overlays the picture on the initials base when a URL is known", () => {
    const { body } = render(CommitRow, { props: { row: withPicture } });
    expect(body).toContain('src="blob:test-avatar-42"');
    expect(body, "the remote URL never reaches the DOM").not.toContain("avatars.githubusercontent.com");
    expect(body).toContain('referrerpolicy="no-referrer"');
    expect(body).toContain("AL");
  });

  it("shows initials only when no URL is known", () => {
    const { body } = render(CommitRow, { props: { row } });
    expect(body).not.toContain("avatars.githubusercontent.com");
    expect(body).toContain("AL");
  });

  it("shows initials only when the setting is off", () => {
    interfaceStore.setShowGithubAvatars(false);
    try {
      const { body } = render(CommitRow, { props: { row: withPicture } });
      expect(body).not.toContain("avatars.githubusercontent.com");
      expect(body).toContain("AL");
    } finally {
      interfaceStore.setShowGithubAvatars(true);
    }
  });
});

describe("CommitRow bisect badges and context menu", () => {
  it("renders inline good, bad, skip, bisect HEAD, and culprit badges", () => {
    const { body } = render(CommitRow, {
      props: {
        row,
        bisectActive: true,
        bisectBadges: [
          { kind: "culprit", label: "culprit", title: "First bad commit" },
          { kind: "bisect-head", label: "bisect HEAD", title: "Current bisect checkout" },
          { kind: "bad", label: "bad", title: "Marked bad" },
          { kind: "good", label: "good", title: "Marked good" },
          { kind: "skip", label: "skip", title: "Skipped commit" },
        ],
      },
    });
    expect(body).toContain('data-bisect-badge="culprit"');
    expect(body).toContain('data-bisect-badge="bisect-head"');
    expect(body).toContain('data-bisect-badge="bad"');
    expect(body).toContain('data-bisect-badge="good"');
    expect(body).toContain('data-bisect-badge="skip"');
    expect(body).toContain("bisect HEAD");
  });

  it("exposes bisect verdict actions in the commit context menu while a bisect is active", () => {
    expect(source).toContain("Start bisect here");
    expect(source).toContain("{#if bisectActive}");
    expect(source).toContain("Mark as good");
    expect(source).toContain("Mark as bad");
    expect(source).toContain("Skip commit");
    expect(source).toContain("bisectMark(repoPath, verdict, row.id)");
    expect(source).toContain('markBisectHere("good")');
    expect(source).toContain('markBisectHere("bad")');
    expect(source).toContain('markBisectHere("skip")');
  });
});
