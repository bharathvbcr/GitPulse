import { beforeEach, describe, expect, it, vi } from "vitest";
import { askChoice, askConfirm } from "../stores/modalStore";
import {
  INERT_NOTICE,
  isAdmitted,
  isFullyTrusted,
  isLinkedWorktree,
  needsExtension,
  parentFolderOf,
  plainReason,
  requestRepositoryTrust,
  type TrustPreview,
} from "./repositoryTrust";

vi.mock("../stores/modalStore", () => ({ askConfirm: vi.fn(), askChoice: vi.fn() }));

const main: TrustPreview = {
  path: "/repo",
  git_dir: "/repo/.git",
  common_dir: "/repo/.git",
  identity: "opaque-identity",
  scope: "none",
  worktrees: 1,
};
const worktree: TrustPreview = {
  ...main,
  path: "/repo/.claude/worktrees/feature",
  git_dir: "/repo/.git/worktrees/feature",
  worktrees: 2,
};
// A repository whose own Git files name no program to run: Git and the read
// tools work with nothing asked, and nothing that runs its code does.
const inert: TrustPreview = { ...main, scope: "inert" };
// The shipped state of every install that trusted a repository before the
// repository became the unit of trust.
const legacy: TrustPreview = { ...main, scope: "checkout", worktrees: 2 };

function invoker(preview: TrustPreview, others: Record<string, unknown> = {}) {
  const calls: Array<{ command: string; args: unknown }> = [];
  const invokeFn = async (command: string, args?: unknown) => {
    calls.push({ command, args });
    if (command in others) {
      const answer = others[command];
      return (
        typeof answer === "function" ? (answer as (a: unknown) => unknown)(args) : answer
      ) as never;
    }
    return (command === "cmd_repository_trust" ? preview : undefined) as never;
  };
  return { calls, invokeFn };
}

async function messageFor(preview: TrustPreview): Promise<string> {
  const { invokeFn } = invoker(preview);
  vi.mocked(askConfirm).mockResolvedValue(false);
  await requestRepositoryTrust(preview.path, "Trust and Open", invokeFn);
  const { message } = vi.mocked(askConfirm).mock.calls[0][0];
  // An approval asked for with no message is the failure these tests exist to
  // catch, so it must not read as an empty string that passes every `toMatch`.
  if (message === undefined) throw new Error("the trust dialog asked for approval with no message");
  return message;
}

describe("repository trust approval", () => {
  beforeEach(() => {
    vi.mocked(askConfirm).mockReset();
    vi.mocked(askChoice).mockReset();
  });

  it("distinguishes a linked worktree by its private Git directory", () => {
    expect(isLinkedWorktree(main)).toBe(false);
    expect(isLinkedWorktree(worktree)).toBe(true);
  });

  // The approval is repository-wide, so the dialog has to say so *before* it is
  // given. Consent to "this checkout" that silently covered its siblings would
  // be the widening happening behind the person granting it.
  it("states that the decision covers every worktree of the repository", async () => {
    const message = await messageFor(main);
    expect(message).toContain("/repo");
    expect(message).toMatch(/covers the whole repository/i);
    expect(message).toMatch(/every linked worktree/i);
  });

  it("names the repository a linked worktree belongs to", async () => {
    const message = await messageFor(worktree);
    expect(message).toContain("/repo/.claude/worktrees/feature");
    expect(message).toMatch(/linked worktree of the repository at \/repo\/\.git/);
    expect(message).toMatch(/covers that whole repository/i);
  });

  it("grants the inspected identity for the canonical path once approved", async () => {
    const { calls, invokeFn } = invoker(worktree);
    vi.mocked(askConfirm).mockResolvedValue(true);
    await expect(requestRepositoryTrust("/alias", "Trust and Open", invokeFn)).resolves.toBe(
      worktree.path,
    );
    expect(calls.map((call) => call.command)).toEqual([
      "cmd_repository_trust",
      "cmd_grant_repository_trust",
    ]);
    expect(calls[1].args).toEqual({ repoPath: worktree.path, expectedIdentity: worktree.identity });
  });

  it("asks nothing and grants nothing for a checkout already covered", async () => {
    const { calls, invokeFn } = invoker({ ...worktree, scope: "repository" });
    await expect(requestRepositoryTrust(worktree.path, "Trust and Open", invokeFn)).resolves.toBe(
      worktree.path,
    );
    expect(calls.map((call) => call.command)).toEqual(["cmd_repository_trust"]);
    expect(askConfirm).not.toHaveBeenCalled();
  });

  it("returns null without granting when the approval is declined", async () => {
    const { calls, invokeFn } = invoker(main);
    vi.mocked(askConfirm).mockResolvedValue(false);
    await expect(requestRepositoryTrust(main.path, "Trust and Open", invokeFn)).resolves.toBeNull();
    expect(calls.map((call) => call.command)).toEqual(["cmd_repository_trust"]);
  });

  describe("an inert repository", () => {
    it("reads Git, and is not trusted", () => {
      expect(isAdmitted(inert)).toBe(true);
      expect(isFullyTrusted(inert)).toBe(false);
      expect(isFullyTrusted({ ...main, scope: "none" })).toBe(false);
      for (const scope of ["checkout", "repository", "folder"] as const) {
        expect(isFullyTrusted({ ...main, scope })).toBe(true);
      }
    });

    // Every caller of requestRepositoryTrust asks because something that runs
    // the repository's code was refused. Returning at once for "inert" would
    // leave the person at a refusal no approval is ever offered for.
    it("is still asked about when something that runs its code was refused", async () => {
      const { calls, invokeFn } = invoker(inert);
      vi.mocked(askConfirm).mockResolvedValue(true);
      await expect(requestRepositoryTrust(inert.path, "Trust Repository", invokeFn)).resolves.toBe(
        inert.path,
      );
      expect(askConfirm).toHaveBeenCalledTimes(1);
      expect(calls.map((call) => call.command)).toEqual([
        "cmd_repository_trust",
        "cmd_grant_repository_trust",
      ]);
    });

    it("says what already works, in the words the app uses for it", async () => {
      const message = await messageFor(inert);
      expect(message).toContain(INERT_NOTICE);
      expect(INERT_NOTICE).toBe("Allowed automatically: nothing in its Git setup runs code.");
      expect(message).toMatch(/scripts, installs, agents and terminals/);
    });

    it("is not described as inert when it is not", async () => {
      expect(await messageFor(main)).not.toContain(INERT_NOTICE);
    });
  });

  describe("a trusted folder", () => {
    it("asks nothing, like any approval", async () => {
      const { calls, invokeFn } = invoker({ ...main, scope: "folder" });
      await expect(requestRepositoryTrust(main.path, "Trust and Open", invokeFn)).resolves.toBe(
        main.path,
      );
      expect(askConfirm).not.toHaveBeenCalled();
      expect(calls.map((call) => call.command)).toEqual(["cmd_repository_trust"]);
    });
  });

  // The regression this whole scope exists for. Under the boolean it replaced,
  // a pre-repository approval read as "trusted" and returned here untouched —
  // so the repository stayed half-dark and nothing ever offered the fix.
  describe("a pre-repository approval", () => {
    it("is admitted, and still has something left to ask", () => {
      expect(isAdmitted(legacy)).toBe(true);
      expect(needsExtension(legacy)).toBe(true);
      expect(needsExtension({ ...legacy, scope: "repository" })).toBe(false);
      expect(needsExtension({ ...legacy, scope: "none" })).toBe(false);
    });

    it("is left alone when the repository has no other working tree", async () => {
      const { calls, invokeFn } = invoker({ ...legacy, worktrees: 1 });
      await expect(requestRepositoryTrust(legacy.path, "Trust and Open", invokeFn)).resolves.toBe(
        legacy.path,
      );
      expect(askConfirm).not.toHaveBeenCalled();
      expect(calls.map((call) => call.command)).toEqual(["cmd_repository_trust"]);
    });

    it("offers an extension that names what is currently unreadable", async () => {
      const message = await messageFor({ ...legacy, worktrees: 6 });
      expect(message).toContain("/repo");
      expect(message).toMatch(/before Waylode covered worktrees/i);
      expect(message).toMatch(/5 other working trees cannot be read/i);
      // It must not read as a first approval: the person did that already.
      expect(message).not.toMatch(/Trust it only if you trust its source/i);
      const { title, confirmLabel } = vi.mocked(askConfirm).mock.calls[0][0];
      expect(title).toMatch(/extend/i);
      expect(confirmLabel).toBe("Extend Trust");
    });

    it("counts a single sibling in the singular", async () => {
      const message = await messageFor(legacy);
      expect(message).toMatch(/1 other working tree cannot be read/i);
      expect(message).not.toMatch(/working trees/i);
    });

    it("grants repository scope when the extension is accepted", async () => {
      const { calls, invokeFn } = invoker(legacy);
      vi.mocked(askConfirm).mockResolvedValue(true);
      await expect(requestRepositoryTrust(legacy.path, "Trust and Open", invokeFn)).resolves.toBe(
        legacy.path,
      );
      expect(calls.map((call) => call.command)).toEqual([
        "cmd_repository_trust",
        "cmd_grant_repository_trust",
      ]);
      expect(calls[1].args).toEqual({ repoPath: legacy.path, expectedIdentity: legacy.identity });
    });

    // Declining an upgrade must not break what already worked. The checkout is
    // admitted either way, so returning null here would turn "not now" into a
    // failed open — a worse outcome than never having asked.
    it("keeps the checkout usable when the extension is declined", async () => {
      const { calls, invokeFn } = invoker(legacy);
      vi.mocked(askConfirm).mockResolvedValue(false);
      await expect(requestRepositoryTrust(legacy.path, "Trust and Open", invokeFn)).resolves.toBe(
        legacy.path,
      );
      expect(calls.map((call) => call.command)).toEqual(["cmd_repository_trust"]);
    });
  });
  // The reason a repository is not allowed automatically is computed by the
  // backend from the repository's own config and was shipped to nobody.
  describe("why a repository is asked about", () => {
    it("says a revoked repository is asked about every time", async () => {
      const message = await messageFor({
        ...main,
        always_ask: true,
        not_inert: "its Git config names a hook",
      });
      expect(message).toContain("You revoked trust for this repository earlier");
      expect(message).toMatch(/trusted folder or an inert Git setup does not admit it/);
      expect(message).not.toContain("Not allowed automatically");
    });

    it("names the first thing in the Git setup that could run a program", async () => {
      const message = await messageFor({ ...main, not_inert: "core.hooksPath is set" });
      expect(message).toContain("Not allowed automatically: core.hooksPath is set.");
    });

    it("shows the reason as bounded plain text, without control characters", async () => {
      const hostile = `core.hooksPath \u001b[31m\u0007\u202eevil\n${"x".repeat(500)}`;
      const message = await messageFor({ ...main, not_inert: hostile });
      const line =
        message.split("\n").find((row) => row.startsWith("Not allowed automatically:")) ?? "";
      // biome-ignore lint/suspicious/noControlCharactersInRegex: intentional control-character/ANSI pattern
      expect(line).not.toMatch(/[\u0000-\u001f\u007f-\u009f\u202a-\u202e]/);
      expect(Array.from(line).length).toBeLessThan(160);
      expect(plainReason(hostile).endsWith("\u2026")).toBe(true);
    });

    it("also drops zero-width characters and the Arabic letter mark, which draw nothing", () => {
      expect(plainReason("core.hooks\u200bPath\u200c is\u200d set\u061c")).toBe(
        "core.hooks Path is set",
      );
    });

    it("adds nothing for a repository that has no reason on record", async () => {
      expect(await messageFor(main)).not.toContain("Not allowed automatically");
      expect(await messageFor({ ...inert, not_inert: "ignored" })).not.toContain(
        "Not allowed automatically",
      );
    });
  });

  describe("trusting the folder the repository sits in", () => {
    const folderPreview = { path: "/", identity: "folder-identity", refused: null, trusted: false };
    const parentOf = (preview: TrustPreview) => parentFolderOf(preview);

    it("takes the parent from the common Git directory, not from a linked worktree", () => {
      expect(parentOf(main)).toBeNull();
      expect(
        parentOf({
          ...main,
          path: "/code/repo",
          common_dir: "/code/repo/.git",
          git_dir: "/code/repo/.git",
        }),
      ).toBe("/code");
      expect(
        parentOf({
          ...main,
          path: "/code/repo/wt",
          common_dir: "/code/repo/.git",
          git_dir: "/code/repo/.git/worktrees/wt",
        }),
      ).toBe("/code");
      expect(parentOf({ ...main, common_dir: "/srv/git/project.git" })).toBe("/srv/git");
    });

    it("offers nothing for a bare drive or a folder inside a Git directory", () => {
      expect(
        parentOf({
          ...main,
          path: "C:\\repo",
          common_dir: "C:\\repo\\.git",
          git_dir: "C:\\repo\\.git",
        }),
      ).toBeNull();
      expect(
        parentOf({
          ...main,
          path: "D:\\code\\repo",
          common_dir: "D:\\code\\repo\\.git",
          git_dir: "D:\\code\\repo\\.git",
        }),
      ).toBe("D:\\code");
      // A submodule's Git directory lives inside its superproject's.
      expect(
        parentOf({
          ...main,
          path: "/code/super/sub",
          common_dir: "/code/super/.git/modules/sub",
          git_dir: "/code/super/.git/modules/sub",
        }),
      ).toBeNull();
    });

    const nested: TrustPreview = {
      ...main,
      path: "/code/repo",
      git_dir: "/code/repo/.git",
      common_dir: "/code/repo/.git",
    };

    it("offers it only when the backend allows that folder, and grants it through the native confirm", async () => {
      const { calls, invokeFn } = invoker(nested, {
        cmd_inspect_trusted_folder: { ...folderPreview, path: "/code" },
        cmd_grant_trusted_folder: true,
      });
      vi.mocked(askChoice).mockResolvedValue("alternate");
      // The read-back after the folder grant sees the repository covered.
      let reads = 0;
      const covered = async (command: string, args?: unknown) => {
        if (command === "cmd_repository_trust" && ++reads > 1)
          return { ...nested, scope: "folder" } as never;
        return invokeFn(command, args);
      };
      await expect(requestRepositoryTrust(nested.path, "Trust Repository", covered)).resolves.toBe(
        nested.path,
      );
      expect(askChoice).toHaveBeenCalledTimes(1);
      const asked = vi.mocked(askChoice).mock.calls[0][0];
      expect(asked.alternateLabel).toBe("Trust code");
      expect(asked.message).toContain("/code");
      expect(calls.map((call) => call.command)).toContain("cmd_grant_trusted_folder");
      expect(calls.map((call) => call.command)).not.toContain("cmd_grant_repository_trust");
      expect(calls.find((call) => call.command === "cmd_grant_trusted_folder")?.args).toEqual({
        path: "/code",
        expectedIdentity: "folder-identity",
      });
    });

    it("returns null when the folder approval is declined in the native dialog", async () => {
      const { invokeFn } = invoker(nested, {
        cmd_inspect_trusted_folder: { ...folderPreview, path: "/code" },
        cmd_grant_trusted_folder: false,
      });
      vi.mocked(askChoice).mockResolvedValue("alternate");
      await expect(
        requestRepositoryTrust(nested.path, "Trust Repository", invokeFn),
      ).resolves.toBeNull();
    });

    it.each([
      [
        "the backend refuses the folder",
        { ...folderPreview, path: "/code", refused: "the home folder cannot be a trusted folder" },
      ],
      ["the folder is already trusted", { ...folderPreview, path: "/code", trusted: true }],
      ["the inspection returned nothing", undefined],
    ])("does not offer it when %s", async (_why, inspected) => {
      const { calls, invokeFn } = invoker(nested, { cmd_inspect_trusted_folder: inspected });
      vi.mocked(askConfirm).mockResolvedValue(false);
      await requestRepositoryTrust(nested.path, "Trust Repository", invokeFn);
      expect(askChoice).not.toHaveBeenCalled();
      expect(askConfirm).toHaveBeenCalledTimes(1);
      expect(calls.map((call) => call.command)).toContain("cmd_inspect_trusted_folder");
    });

    it("does not offer it for a revoked repository, which a folder cannot admit", async () => {
      const { calls, invokeFn } = invoker(
        { ...nested, always_ask: true },
        { cmd_inspect_trusted_folder: { ...folderPreview, path: "/code" } },
      );
      vi.mocked(askConfirm).mockResolvedValue(false);
      await requestRepositoryTrust(nested.path, "Trust Repository", invokeFn);
      expect(askChoice).not.toHaveBeenCalled();
      expect(calls.map((call) => call.command)).not.toContain("cmd_inspect_trusted_folder");
    });

    it("does not offer it when extending an older approval", async () => {
      const { calls, invokeFn } = invoker(
        { ...nested, scope: "checkout", worktrees: 2 },
        { cmd_inspect_trusted_folder: { ...folderPreview, path: "/code" } },
      );
      vi.mocked(askConfirm).mockResolvedValue(false);
      await requestRepositoryTrust(nested.path, "Trust Repository", invokeFn);
      expect(askChoice).not.toHaveBeenCalled();
      expect(calls.map((call) => call.command)).not.toContain("cmd_inspect_trusted_folder");
    });

    it("still grants the repository when the person picks the primary answer", async () => {
      const { calls, invokeFn } = invoker(nested, {
        cmd_inspect_trusted_folder: { ...folderPreview, path: "/code" },
      });
      vi.mocked(askChoice).mockResolvedValue("confirm");
      await expect(requestRepositoryTrust(nested.path, "Trust Repository", invokeFn)).resolves.toBe(
        nested.path,
      );
      expect(calls.map((call) => call.command)).toContain("cmd_grant_repository_trust");
    });
  });
  describe("announcing a grant", () => {
    beforeEach(() => {
      vi.mocked(askConfirm).mockReset();
      vi.mocked(askChoice).mockReset();
    });

    it("is announced for every approval recorded, so the sidebar notice can re-read, and not for a decline or an early pass", async () => {
      const { trustGranted } = await import("./trustExtension");
      const { get } = await import("svelte/store");
      const before = get(trustGranted)?.count ?? 0;
      vi.mocked(askConfirm).mockResolvedValue(true);
      await requestRepositoryTrust(inert.path, "Trust Repository", invoker(inert).invokeFn);
      expect(get(trustGranted)).toEqual({ path: inert.path, count: before + 1 });
      vi.mocked(askConfirm).mockResolvedValue(false);
      await requestRepositoryTrust(inert.path, "Trust Repository", invoker(inert).invokeFn);
      await requestRepositoryTrust(
        main.path,
        "Trust Repository",
        invoker({ ...main, scope: "repository" }).invokeFn,
      );
      expect(get(trustGranted)?.count).toBe(before + 1);
    });
  });

  describe("a launch that only starts a session", () => {
    beforeEach(() => {
      vi.mocked(askConfirm).mockReset();
      vi.mocked(askChoice).mockReset();
    });

    it("passes on an older approval without offering the worktree extension", async () => {
      const { calls, invokeFn } = invoker(legacy);
      await expect(
        requestRepositoryTrust(legacy.path, "Trust Repository", invokeFn, {
          offerExtension: false,
        }),
      ).resolves.toBe(legacy.path);
      expect(askConfirm).not.toHaveBeenCalled();
      expect(askChoice).not.toHaveBeenCalled();
      expect(calls.map((call) => call.command)).toEqual(["cmd_repository_trust"]);
    });

    it("still asks for an inert repository, which has no approval", async () => {
      vi.mocked(askConfirm).mockResolvedValue(false);
      const { invokeFn } = invoker(inert);
      await expect(
        requestRepositoryTrust(inert.path, "Trust Repository", invokeFn, { offerExtension: false }),
      ).resolves.toBeNull();
      expect(askConfirm).toHaveBeenCalledTimes(1);
    });
  });
});
