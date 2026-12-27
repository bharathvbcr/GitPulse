// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TerminalAgentTouchedFilePayload } from "../terminal/agentEvents";

const host = vi.hoisted(() => ({ invoke: vi.fn(), send: vi.fn(async () => true) }));
vi.mock("../ipc/invoke", () => ({ invoke: host.invoke }));
vi.mock("../terminal/sendFromPage", () => ({ sendToAgentFromPage: host.send }));

import {
  addFilesToTray,
  createAgentFileActivity,
  describeTray,
  editsIn,
  lineCount,
  rangeKeys,
  sendRowsToAgent,
} from "./agentFileActivity";
import { clearTray, MAX_TRAY_ENTRIES, trayFor, trayText } from "../terminal/contextTray";

function activity(limit?: number) {
  let touch: (payload: TerminalAgentTouchedFilePayload) => void = () => {};
  const subscribe = vi.fn((fn: typeof touch) => ((touch = fn), () => {}));
  let clock = 0;
  const store = createAgentFileActivity(subscribe, (id) => `agent ${id}`, () => ++clock, limit);
  store.start();
  return {
    store,
    subscribe,
    touch: (path: string, extra: Partial<TerminalAgentTouchedFilePayload> = {}) =>
      touch({ id: "1", repo_path: "/repo", path, artifact: false, ...extra }),
    files: (checkout: string | null = "/repo") => editsIn(get(store), checkout),
  };
}

describe("agentFileActivity", () => {
  it("marks what an agent reported, in the checkout it reported it for", () => {
    const a = activity();
    a.touch("src/a.ts");
    a.touch("src/a.ts", { repo_path: "/other", id: "2" });
    expect(a.files().files.get("src/a.ts")).toEqual({ agent: "agent 1", at: 1 });
    expect(a.files("/repo/").files.size).toBe(1);
    expect(a.files("/other").files.get("src/a.ts")?.agent).toBe("agent 2");
    expect(a.files("/third").files.size).toBe(0);
    expect(a.files(null).files.size).toBe(0);
  });

  it("ignores an artifact, whose path is not in the checkout", () => {
    const a = activity();
    a.touch("plan.md", { artifact: true });
    expect(a.files().files.size).toBe(0);
  });

  it("hands readers a new value for every edit, so a second one is drawn", () => {
    const a = activity();
    a.touch("a");
    const first = a.files();
    a.touch("b");
    expect(a.files()).not.toBe(first);
  });

  it("keeps the latest edits at the limit and counts what it left out", () => {
    const a = activity(2);
    for (const path of ["a", "b", "a", "c"]) a.touch(path);
    expect([...a.files().files.keys()]).toEqual(["a", "c"]);
    expect(a.files().dropped).toBe(1);
  });

  it("follows the event once however many trees open", () => {
    const a = activity();
    a.store.start();
    expect(a.subscribe).toHaveBeenCalledTimes(1);
  });
});

describe("sendRowsToAgent", () => {
  it("sends one reference per row for the tree's checkout, a folder with a slash", async () => {
    await sendRowsToAgent([{ kind: "file", path: "src/a.ts" }, { kind: "dir", path: "docs" }], "/wt");
    expect(host.send).toHaveBeenCalledWith("@src/a.ts @docs/ ", "/wt");
  });

  it("shows a control character in a name instead of sending it", async () => {
    await sendRowsToAgent([{ kind: "file", path: "a\nrm -rf" }], "/wt");
    expect(host.send).toHaveBeenLastCalledWith("@a\\nrm -rf ", "/wt");
  });
});

describe("addFilesToTray", () => {
  beforeEach(() => {
    clearTray("/repo");
    host.invoke.mockReset();
  });

  it("adds each file as its whole range, reading the checkout on show", async () => {
    host.invoke.mockResolvedValue("one\ntwo\n");
    expect(await addFilesToTray(["a.ts"], "/repo", "/wt")).toEqual({ added: 1, already: 0, refused: [] });
    expect(host.invoke).toHaveBeenCalledWith("cmd_get_file_content", { repoPath: "/wt", filePath: "a.ts", commitId: null });
    expect(trayText(trayFor("/repo"))).toBe("@a.ts#L1-L2 ");
    expect(await addFilesToTray(["a.ts"], "/repo", "/wt")).toMatchObject({ added: 0, already: 1 });
  });

  it("reports every file it could not add and still adds the rest", async () => {
    host.invoke.mockRejectedValueOnce(new Error("File is binary")).mockResolvedValueOnce("").mockResolvedValueOnce("x");
    const outcome = await addFilesToTray(["i.png", "empty", "a"], "/repo", "/repo");
    expect(outcome).toEqual({ added: 1, already: 0, refused: ["i.png: File is binary", "empty: the file is empty"] });
    expect(describeTray(outcome)).toBe(
      "Added 1 file to the context tray. 2 files not added. i.png: File is binary; empty: the file is empty.",
    );
  });

  it("says how many a full tray refused", async () => {
    host.invoke.mockResolvedValue("x");
    const outcome = await addFilesToTray(Array.from({ length: MAX_TRAY_ENTRIES + 5 }, (_, i) => `f${i}`), "/repo", "/repo");
    expect(outcome.added).toBe(MAX_TRAY_ENTRIES);
    expect(describeTray(outcome)).toContain("5 files not added.");
    expect(describeTray(outcome)).toContain("and 2 more.");
  });
});

describe("lineCount", () => {
  it.each([["", 0], ["a", 1], ["a\n", 1], ["a\nb", 2], ["\n", 1]])("%j has %i", (text, lines) => {
    expect(lineCount(text)).toBe(lines);
  });
});

describe("rangeKeys", () => {
  const rows = ["a", "b", "c", "d"].map((key) => ({ key }));
  it("takes everything between the anchor and the target, either way round", () => {
    expect([...rangeKeys(rows, "b", 3)]).toEqual(["b", "c", "d"]);
    expect([...rangeKeys(rows, "d", 2)]).toEqual(["c", "d"]);
  });
  it("takes the target alone when the anchor is gone", () => {
    expect([...rangeKeys(rows, "z", 1)]).toEqual(["b"]);
    expect([...rangeKeys(rows, null, 0)]).toEqual(["a"]);
  });
});
