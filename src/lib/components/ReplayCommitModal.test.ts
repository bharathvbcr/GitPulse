import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { compile } from "svelte/compiler";
import ReplayCommitModal from "./ReplayCommitModal.svelte";
import { askReplayOptions, cancelReplayPrompt } from "../stores/modalStore";

const source = readFileSync(new URL("./ReplayCommitModal.svelte", import.meta.url), "utf8");

afterEach(() => {
  cancelReplayPrompt();
});

describe("ReplayCommitModal", () => {
  it("renders nothing when no replay prompt is pending", () => {
    const { body } = render(ReplayCommitModal);
    expect(body).not.toContain("Mainline parent");
  });

  it("renders 1-based parent radios with short SHAs, summaries, and no-commit checkbox", () => {
    void askReplayOptions({
      action: "cherry-pick",
      commitId: "abcdef1234567890abcdef1234567890abcdef12",
      summary: "Merge branch 'feature' into main",
      parents: [
        {
          index: 1,
          id: "1111111aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
          summary: "Update main",
        },
        {
          index: 2,
          id: "2222222bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        },
      ],
      initialNoCommit: false,
    });

    const { body } = render(ReplayCommitModal);
    expect(body).toContain("Cherry-pick merge commit");
    expect(body).toContain("abcdef1");
    expect(body).toContain("Parent 1");
    expect(body).toContain("1111111");
    expect(body).toContain("Update main");
    expect(body).toContain("Parent 2");
    expect(body).toContain("2222222");
    expect(body).toContain('type="radio"');
    expect(body).toContain("Stage changes without committing");
  });

  it("renders all parents dynamically for octopus merges", () => {
    void askReplayOptions({
      action: "revert",
      commitId: "fedcba9876543210fedcba9876543210fedcba98",
      parents: [
        { index: 1, id: "1111111aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", summary: "Base" },
        { index: 2, id: "2222222bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", summary: "Topic A" },
        { index: 3, id: "3333333ccccccccccccccccccccccccccccccccc" },
      ],
      initialNoCommit: true,
    });

    const { body } = render(ReplayCommitModal);
    expect(body).toContain("Revert merge commit");
    expect(body).toContain("Parent 1");
    expect(body).toContain("Parent 2");
    expect(body).toContain("Parent 3");
    expect(body).toContain("3333333");
    expect(body).toContain("Topic A");
    expect(body).not.toContain("undefined");
  });

  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });
});
