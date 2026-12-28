// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { canonical, createFolderSync, type SettingsFolderStatus } from "./folderSync";
import { describeSetting } from "./folderSyncText";

/** One copy of the folder. Two computers can share it, or each have their own. */
interface Drive {
  text: string | null;
}

let computers = 0;

/** A computer with its own settings and record, as `settings_folder.rs` keeps them. */
function computer(drive: Drive, settings: Record<string, unknown>, options: { refuses?: string[] } = {}) {
  const self = { drive, settings: { ...settings }, base: null as string | null, on: true, problem: null as string | null, writes: 0, beforeCommit: null as (() => void) | null, duringApply: null as (() => void) | null, cannotSave: [] as string[], recordFails: false, kept: "" };
  const name = `c${(computers += 1)}`;
  const status = (): SettingsFolderStatus =>
    self.on
      ? { folder: "/shared", text: self.drive.text, revision: self.drive.text, base: self.base, computer: name, problem: self.problem }
      : { folder: null, text: null, revision: null, base: null, computer: "", problem: null };
  const sync = createFolderSync({
    status: async () => status(),
    chooseFolder: async () => { self.on = true; self.base = null; return status(); },
    stop: async () => { self.on = false; self.base = null; return status(); },
    commit: async ({ revision, text, base }) => {
      self.beforeCommit?.();
      self.beforeCommit = null;
      if (revision !== self.drive.text) return { stale: true, status: status() };
      if (text !== null) { self.drive.text = text; self.writes += 1; }
      if (self.recordFails) throw new Error("disk full");
      self.base = base;
      return { stale: false, status: status() };
    },
    read: () => ({ ...self.settings }),
    kept: (computer) => self.kept === computer,
    keep: (computer) => { self.kept = computer; },
    apply: async (incoming) => {
      const refused = Object.keys(incoming).filter((key) => options.refuses?.includes(key));
      const values: Record<string, unknown> = {};
      for (const [key, value] of Object.entries(incoming)) {
        if (self.cannotSave.includes(key)) continue;
        if (!refused.includes(key)) self.settings[key] = value;
        values[key] = self.settings[key];
      }
      self.duringApply?.();
      self.duringApply = null;
      return { values, refused, problem: self.cannotSave.length > 0 ? "could not be saved" : null };
    },
    now: () => 1,
  });
  return Object.assign(self, { sync, state: () => get(sync) });
}

const START = { density: "compact", tabWidth: 2 };
const inFile = (drive: Drive) => JSON.parse(drive.text!).settings as Record<string, unknown>;

async function pair() {
  const drive: Drive = { text: null };
  const a = computer(drive, START);
  const b = computer(drive, START);
  await a.sync.sync();
  await b.sync.sync();
  return { drive, a, b };
}

describe("settings through a folder", () => {
  it("brings two computers together, each taking what only the other changed", async () => {
    const { drive, a, b } = await pair();
    a.settings.density = "spacious";
    b.settings.tabWidth = 8;
    for (const each of [a, b, a]) await each.sync.sync();
    const both = { density: "spacious", tabWidth: 8 };
    expect(a.settings).toEqual(both);
    expect(b.settings).toEqual(both);
    expect(inFile(drive)).toEqual(both);
    expect([a, b].flatMap((each) => each.state().conflicts)).toEqual([]);
  });

  it("is quiet once together: no more writes, whoever looks", async () => {
    const { drive, a, b } = await pair();
    const [text, writes] = [drive.text, a.writes + b.writes];
    for (let i = 0; i < 3; i += 1) for (const each of [a, b]) await each.sync.sync();
    expect([drive.text, a.writes + b.writes]).toEqual([text, writes]);
  });

  it("shows a setting changed on both and touches neither, while the rest still syncs", async () => {
    const { drive, a, b } = await pair();
    a.settings.density = "spacious";
    b.settings.density = "comfortable";
    b.settings.tabWidth = 4;
    await a.sync.sync();
    await b.sync.sync();
    expect(b.state().conflicts).toEqual([{ key: "density", local: "comfortable", file: "spacious" }]);
    expect(b.settings.density).toBe("comfortable");
    expect(inFile(drive)).toEqual({ density: "spacious", tabWidth: 4 });
    // Looking again does not settle it.
    await b.sync.sync();
    expect(b.state().conflicts).toHaveLength(1);
  });

  it.each([["local", "comfortable"], ["file", "spacious"]] as const)("settles a conflict with %s", async (side, wins) => {
    const { drive, a, b } = await pair();
    a.settings.density = "spacious";
    b.settings.density = "comfortable";
    await a.sync.sync();
    await b.sync.sync();
    await b.sync.resolve(b.state().conflicts, side);
    await a.sync.sync();
    expect([a.settings.density, b.settings.density, inFile(drive).density]).toEqual([wins, wins, wins]);
    expect([a, b].flatMap((each) => each.state().conflicts)).toEqual([]);
  });

  it("does not settle a conflict that is no longer the one that was shown", async () => {
    const { a, b } = await pair();
    a.settings.density = "spacious";
    b.settings.density = "comfortable";
    await a.sync.sync();
    await b.sync.sync();
    const shown = b.state().conflicts;
    a.settings.density = "huge";
    await a.sync.sync();
    await b.sync.resolve(shown, "file");
    expect(b.settings.density).toBe("comfortable");
    expect(b.state().conflicts).toEqual([{ key: "density", local: "comfortable", file: "huge" }]);
  });

  it("asks before it replaces settings the first time a folder already has some", async () => {
    const { drive } = await pair();
    const c = computer(drive, { density: "spacious", tabWidth: 2 });
    await c.sync.sync();
    expect(c.settings.density).toBe("spacious");
    expect(c.state().conflicts.map(({ key }) => key)).toEqual(["density"]);
    expect(inFile(drive).density).toBe("compact");
  });

  it("shows a change that the sync app dropped for another computer's", async () => {
    const { drive, a, b } = await pair();
    // Apart: each writes to its own copy of the folder.
    const c = computer(drive, START);
    await c.sync.sync();
    b.drive = { text: drive.text };
    a.settings.density = "spacious";
    b.settings.density = "comfortable";
    await a.sync.sync();
    await b.sync.sync();
    // Back together: the sync app keeps A's copy, and B's is gone.
    b.drive = drive;
    await b.sync.sync();
    expect(b.settings.density).toBe("comfortable");
    expect(b.state().conflicts).toEqual([{ key: "density", local: "comfortable", file: "spacious" }]);
    // One that had changed nothing just follows.
    await c.sync.sync();
    expect([c.settings.density, c.state().conflicts]).toEqual(["spacious", []]);
    // An ordinary later change to B's own write is not a conflict.
    await b.sync.resolve(b.state().conflicts, "local");
    await a.sync.sync();
    a.settings.density = "compact";
    await a.sync.sync();
    await b.sync.sync();
    expect([b.settings.density, b.state().conflicts]).toEqual(["compact", []]);
  });

  it("merges again when another computer wrote in between", async () => {
    const { drive, a, b } = await pair();
    a.settings.density = "spacious";
    await a.sync.sync();
    b.settings.tabWidth = 8;
    const newer = JSON.parse(drive.text!);
    b.beforeCommit = () => {
      newer.settings.density = "comfortable";
      newer.history.density.c0 = 1;
      drive.text = JSON.stringify(newer);
    };
    await b.sync.sync();
    expect(b.state().conflicts).toEqual([]);
    expect(b.settings).toEqual({ density: "comfortable", tabWidth: 8 });
    expect(inFile(drive)).toEqual({ density: "comfortable", tabWidth: 8 });
  });

  it("keeps in the file what this version does not know or cannot use", async () => {
    const drive: Drive = {
      text: JSON.stringify({ schema: "waylode-settings/1", later: { a: 1 }, settings: { ...START, density: "newer", unheard: [1] } }),
    };
    const a = computer(drive, { tabWidth: 2 }, { refuses: ["density"] });
    await a.sync.sync();
    a.settings.density = "compact";
    await a.sync.sync();
    await a.sync.resolve(a.state().conflicts, "file");
    expect(a.state().notUsed).toEqual(["density"]);
    a.settings.tabWidth = 4;
    await a.sync.sync();
    expect(inFile(drive)).toEqual({ density: "newer", tabWidth: 4, unheard: [1] });
    expect(JSON.parse(drive.text!).later).toEqual({ a: 1 });
    // Changing it here would take the newer value away from the others: ask.
    a.settings.density = "spacious";
    await a.sync.sync();
    expect(a.state().conflicts.map(({ key }) => key)).toEqual(["density"]);
    expect(inFile(drive).density).toBe("newer");
  });

  it.each([
    ["{", /not valid JSON/],
    ["<<<<<<< HEAD", /not valid JSON/],
    [JSON.stringify({ schema: "waylode-settings/2", settings: {} }), /newer version/],
    ["[]", /not a Waylode settings file/],
  ])("leaves a file it cannot read alone: %s", async (text, says) => {
    const { drive, a } = await pair();
    drive.text = text;
    a.settings.density = "spacious";
    await a.sync.sync();
    expect(drive.text).toBe(text);
    expect(a.state().problem).toMatch(says);
    expect(a.state().folder).toBe("/shared");
  });

  it("does nothing while the folder is away, and carries on when it is back", async () => {
    const { drive, a } = await pair();
    a.problem = "The folder is not there now.";
    a.settings.density = "spacious";
    await a.sync.sync();
    expect(a.state().problem).toBe(a.problem);
    expect(inFile(drive).density).toBe("compact");
    a.problem = null;
    await a.sync.sync();
    expect([a.state().problem, inFile(drive).density]).toEqual([null, "spacious"]);
  });

  it("asks before writing again a file that has gone", async () => {
    const { drive, a } = await pair();
    drive.text = null;
    await a.sync.sync();
    expect([drive.text, a.state().missing]).toEqual([null, true]);
    await a.sync.writeAgain();
    expect([inFile(drive), a.state().missing]).toEqual([START, false]);
  });

  it("writes nothing when it is off, and stopping leaves both sides as they are", async () => {
    const { drive, a } = await pair();
    await a.sync.stop();
    const text = drive.text;
    a.settings.density = "spacious";
    await a.sync.sync();
    expect([drive.text, a.settings.density, a.state().folder]).toEqual([text, "spacious", null]);
  });

  it("spells a value one way whatever the order of its keys", () => {
    expect(canonical({ b: 1, a: { d: 1, c: 2 } })).toBe(canonical({ a: { c: 2, d: 1 }, b: 1 }));
    expect(canonical([1, 2])).not.toBe(canonical([2, 1]));
  });

  it("asks before it takes shortcuts, which can approve or push, even when only the folder's changed", async () => {
    const drive: Drive = { text: null };
    const [a, b] = [computer(drive, { keybindings: { "Ctrl+K": "palette" } }), computer(drive, { keybindings: { "Ctrl+K": "palette" } })];
    await a.sync.sync();
    await b.sync.sync();
    a.settings.keybindings = { j: "mavi.approve" };
    await a.sync.sync();
    await b.sync.sync();
    expect(b.settings.keybindings).toEqual({ "Ctrl+K": "palette" });
    expect(b.state().conflicts).toMatchObject([{ key: "keybindings", onlyFile: true }]);
    await b.sync.resolve(b.state().conflicts, "file");
    expect(b.settings.keybindings).toEqual({ j: "mavi.approve" });
    expect(b.state().conflicts).toEqual([]);
  });

  it("asks before a feature that is off here is turned back on, and takes one that is turned off", async () => {
    const drive: Drive = { text: null };
    const [a, b] = [computer(drive, { disabledFeatures: ["bg:ci-watch"] }), computer(drive, { disabledFeatures: ["bg:ci-watch"] })];
    await a.sync.sync();
    await b.sync.sync();
    // One on and another off in the same change is still a change that turns one on.
    for (const theirs of [[], ["view:health"]]) {
      a.settings.disabledFeatures = theirs;
      await a.sync.sync();
      await b.sync.sync();
      expect(b.settings.disabledFeatures).toEqual(["bg:ci-watch"]);
      expect(b.state().conflicts).toEqual([{ key: "disabledFeatures", local: ["bg:ci-watch"], file: theirs, onlyFile: true }]);
    }
    await b.sync.resolve(b.state().conflicts, "file");
    expect(b.settings.disabledFeatures).toEqual(["view:health"]);
    a.settings.disabledFeatures = ["view:health", "bg:ci-watch"];
    await a.sync.sync();
    await b.sync.sync();
    expect([b.settings.disabledFeatures, b.state().conflicts]).toEqual([["view:health", "bg:ci-watch"], []]);
  });

  describe("after this computer lost its preferences", () => {
    /** A has settings of its own agreed with B, and then its storage is cleared. */
    async function lost() {
      const { drive, a, b } = await pair();
      Object.assign(a.settings, { density: "spacious", tabWidth: 8 });
      await a.sync.sync();
      await b.sync.sync();
      Object.assign(a.settings, START);
      a.kept = "";
      return { drive, a, b };
    }
    const MINE = { density: "spacious", tabWidth: 8 };

    it("shows the defaults instead of sending them out, however often it looks", async () => {
      const { drive, a, b } = await lost();
      for (let i = 0; i < 2; i += 1) {
        await a.sync.sync();
        expect(a.state().conflicts).toEqual([
          { key: "density", local: "compact", file: "spacious" },
          { key: "tabWidth", local: 2, file: 8 },
        ]);
      }
      await b.sync.sync();
      expect([inFile(drive), b.settings]).toEqual([MINE, MINE]);
      // Settling one of them does not send the other.
      await a.sync.resolve(a.state().conflicts.slice(0, 1), "file");
      await a.sync.sync();
      expect([a.state().conflicts.map(({ key }) => key), inFile(drive)]).toEqual([["tabWidth"], MINE]);
      // Once all are settled, a change here goes out as before.
      await a.sync.resolve(a.state().conflicts, "file");
      a.settings.density = "comfortable";
      await a.sync.sync();
      expect([a.state().conflicts, inFile(drive)]).toEqual([[], { density: "comfortable", tabWidth: 8 }]);
    });

    it("writes a file that has gone again from what was agreed, and not from the defaults", async () => {
      const { drive, a } = await lost();
      drive.text = null;
      await a.sync.writeAgain();
      expect(inFile(drive)).toEqual(MINE);
      expect(a.state().conflicts.map(({ key }) => key)).toEqual(["density", "tabWidth"]);
    });

    it("still sends features and shortcuts, which are kept elsewhere", async () => {
      const drive: Drive = { text: null };
      const a = computer(drive, { disabledFeatures: ["x"], density: "compact" });
      await a.sync.sync();
      a.kept = "";
      a.settings.disabledFeatures = ["x", "y"];
      await a.sync.sync();
      expect([inFile(drive).disabledFeatures, a.state().conflicts]).toEqual([["x", "y"], []]);
    });
  });

  it("does not take a list in another order for a change", async () => {
    const drive: Drive = { text: null };
    const a = computer(drive, { disabledFeatures: ["x", "y"], viewOrder: ["x", "y"] });
    const b = computer(drive, { disabledFeatures: ["y", "x"], viewOrder: ["y", "x"] });
    await a.sync.sync();
    await b.sync.sync();
    expect(b.state().conflicts.map(({ key }) => key)).toEqual(["viewOrder"]);
    b.settings.disabledFeatures = ["z", "y", "x"];
    await b.sync.sync();
    await a.sync.sync();
    expect(a.settings.disabledFeatures).toEqual(["z", "y", "x"]);
  });

  it("sends out a change made here while the file's was being applied", async () => {
    const { drive, a, b } = await pair();
    a.settings.tabWidth = 4;
    await a.sync.sync();
    b.duringApply = () => { b.settings.tabWidth = 8; };
    await b.sync.sync();
    await b.sync.sync();
    await a.sync.sync();
    expect([a.settings.tabWidth, b.settings.tabWidth, inFile(drive).tabWidth]).toEqual([8, 8, 8]);
  });

  it("keeps syncing the rest when one setting cannot be saved, and tries it again", async () => {
    const { drive, a, b } = await pair();
    a.settings.density = "spacious";
    await a.sync.sync();
    b.cannotSave = ["density"];
    b.settings.tabWidth = 8;
    await b.sync.sync();
    expect([b.settings.density, b.state().problem, inFile(drive)]).toEqual(["compact", "could not be saved", { density: "spacious", tabWidth: 8 }]);
    b.cannotSave = [];
    await b.sync.sync();
    expect([b.settings.density, b.state().problem, b.state().conflicts]).toEqual(["spacious", null, []]);
  });

  it("knows its own write even if it could not note it down", async () => {
    const { drive, a, b } = await pair();
    b.drive = { text: drive.text };
    a.settings.density = "spacious";
    a.recordFails = true;
    await a.sync.sync();
    expect(a.state().problem).toBe("disk full");
    a.recordFails = false;
    await a.sync.sync();
    b.settings.density = "comfortable";
    await b.sync.sync();
    a.drive = b.drive;
    await a.sync.sync();
    expect(a.state().conflicts).toEqual([{ key: "density", local: "spacious", file: "comfortable" }]);
  });

  it("follows a computer that wrote many times while this one was away", async () => {
    const { a, b } = await pair();
    a.settings.tabWidth = 4;
    await a.sync.sync();
    await b.sync.sync();
    for (let n = 0; n < 60; n += 1) { b.settings.tabWidth = 100 + n; await b.sync.sync(); }
    await a.sync.sync();
    expect([a.settings.tabWidth, a.state().conflicts]).toEqual([159, []]);
  });

  it("does not give two writes one number, after the sync app put an older file back", async () => {
    const { drive, a, b } = await pair();
    a.settings.density = "spacious";
    await a.sync.sync();
    const doc = JSON.parse(drive.text!);
    const [name, count] = Object.entries(doc.history.density as Record<string, number>).sort((x, y) => y[1] - x[1])[0]!;
    // The same value, from a copy that has not seen the last write.
    drive.text = JSON.stringify({ ...doc, history: { ...doc.history, density: { [name]: count - 1 } } });
    await a.sync.sync();
    a.settings.density = "comfortable";
    await a.sync.sync();
    // Now the file of the write before that comes back.
    drive.text = JSON.stringify(doc);
    await a.sync.sync();
    expect(a.settings.density).toBe("comfortable");
    expect(a.state().conflicts).toEqual([{ key: "density", local: "comfortable", file: "spacious" }]);
    // Having taken the file's side, an ordinary change is not asked about.
    await a.sync.resolve(a.state().conflicts, "file");
    await b.sync.sync();
    b.settings.density = "compact";
    await b.sync.sync();
    await a.sync.sync();
    expect([a.settings.density, a.state().conflicts]).toEqual(["compact", []]);
  });

  it("says what it cannot use for as long as the file holds it, over a restart too", async () => {
    const { drive } = await pair();
    const c = computer(drive, START, { refuses: ["density"] });
    await c.sync.sync();
    const put = (density: string) => {
      const doc = JSON.parse(drive.text!);
      drive.text = JSON.stringify({ ...doc, settings: { ...doc.settings, density } });
    };
    put("newer");
    // Another computer writes at that moment, so it is merged in two rounds.
    c.beforeCommit = () => { drive.text = `${drive.text} `; };
    await c.sync.sync();
    expect(c.state().notUsed).toEqual(["density"]);
    const again = computer(drive, START, { refuses: ["density"] });
    again.base = c.base;
    await again.sync.sync();
    expect(again.state().notUsed).toEqual(["density"]);
    put("compact");
    await again.sync.sync();
    expect(again.state().notUsed).toEqual([]);
  });

  it("settles whatever two or three computers do, in any order, and loses nothing unseen", async () => {
    let seed = 7;
    const pick = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
    for (let game = 0; game < 200; game += 1) {
      const drive: Drive = { text: null };
      const all = Array.from({ length: 2 + pick(2) }, () => computer(drive, START));
      for (let step = 0; step < 30; step += 1) {
        const one = all[pick(all.length)]!;
        const move = pick(5);
        if (move < 2) one.settings[pick(2) ? "density" : "tabWidth"] = pick(6);
        else if (move < 4) await one.sync.sync();
        else await one.sync.resolve(one.state().conflicts, pick(2) ? "local" : "file");
      }
      for (let round = 0; round < 6; round += 1) {
        for (const one of all) { await one.sync.sync(); await one.sync.resolve(one.state().conflicts, "local"); }
      }
      const writes = all.map((one) => one.writes);
      for (const one of all) await one.sync.sync();
      expect(all.map((one) => one.settings), `game ${game}`).toEqual(all.map(() => inFile(drive)));
      expect(all.map((one) => one.writes)).toEqual(writes);
    }
  });

  it("describes a long value by everything that differs", () => {
    const keys = (chord: string) => ({ preset: "default", keys: { version: 2, global: { "Ctrl+K": "palette", [chord]: "fetch" } } });
    expect(describeSetting({ key: "keybindings", local: keys("Ctrl+1"), file: keys("Ctrl+2") })).toEqual([
      { name: "global Ctrl+1", local: "fetch", file: "not set" },
      { name: "global Ctrl+2", local: "not set", file: "fetch" },
    ]);
  });

  it("describes the leader key that would be used, wherever the file says it", () => {
    const keys = (outer: string | undefined, inner: string) => ({ preset: "default", leaderKey: outer, keys: { version: 2, leader_key: inner } });
    const said = (file: unknown) => describeSetting({ key: "keybindings", local: keys("Ctrl+K", "Ctrl+K"), file });
    expect(said(keys("Ctrl+K", ""))).toEqual([{ name: "leaderKey", local: "Ctrl+K", file: "not set" }]);
    expect(said(keys(undefined, "Ctrl+K"))).toEqual([{ name: "leaderKey", local: "Ctrl+K", file: "Space" }]);
    expect(said(keys("Ctrl+K", "Alt+X"))).toEqual([]);
  });
});
