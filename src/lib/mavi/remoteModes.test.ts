// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn(async () => null) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { MAVI_MODES, MAVI_SSH_MODE_NOTE, MAVI_SSH_MODES, maviModeHint, maviModesFor } from "./client";

const here = dirname(fileURLToPath(import.meta.url));
const read = (...parts: string[]) => readFileSync(join(here, ...parts), "utf8");

describe("remote Manvi threads offer only the remote modes (spec 004 T-06)", () => {
  it("offers Plan only, Ask first and Edit files over ssh, and every mode on this Mac", () => {
    expect(maviModesFor(true).map((m) => m.id)).toEqual(["inspect", "ask", "edit"]);
    expect(maviModesFor(false)).toBe(MAVI_MODES);
    for (const unattended of ["auto_review", "preapproved", "bypass"] as const) {
      expect(MAVI_SSH_MODES).not.toContain(unattended);
    }
    expect(MAVI_SSH_MODE_NOTE).toMatch(/command gate does not run on this host/);
    expect(MAVI_SSH_MODE_NOTE).toMatch(/Codex asks before each edit there, also in Edit files/);
  });

  it("says what Codex does over ssh in the hints too, as the note below them does", () => {
    const hint = (id: string, backend: "claude" | "codex", onHost: boolean) =>
      maviModeHint(MAVI_MODES.find((m) => m.id === id)!, backend, onHost);
    expect(hint("edit", "codex", true)).toMatch(/^Asks before each edit/);
    expect(hint("inspect", "codex", true)).toMatch(/Asks nothing/);
    for (const m of MAVI_MODES) {
      expect(hint(m.id, "claude", true)).toBe(m.hint);
      expect(hint(m.id, "codex", false)).toBe(m.hint);
    }
    // Every picker is told the agent, and shows its hints from here only.
    const picker = read("..", "components", "mavi", "MaviModePicker.svelte");
    expect(picker.match(/maviModeHint\((modeInfo|m), backend, onHost\)/g)).toHaveLength(2);
    expect(picker).not.toMatch(/\{(modeInfo|m)\.hint\}/);
    const pane = read("..", "components", "mavi", "MaviPane.svelte");
    expect(pane.match(/remote=\{record\.target\.kind === "ssh"\}\s+\{backend\}/g)).toHaveLength(3);
    expect(read("..", "components", "mavi", "MaviComposer.svelte")).toMatch(/\{remote\}\s+\{backend\}/);
    expect(read("..", "components", "mavi", "MaviNewThread.svelte")).toMatch(/remote=\{where === "ssh"\}\s+backend=\{agent\}/);
  });

  it("documents Codex and custom agents on SSH hosts as something that works", () => {
    const docs = (name: string) => read("..", "..", "..", "docs", name).replace(/\s+/g, " ");
    const notYet = docs("MANVI_CHAT.md").split("## Not yet")[1].split("## ")[0];
    expect(notYet).toContain("Restoring files to a turn from the conversation");
    expect(notYet).not.toMatch(/SSH host|`&` menu|Attachments in Codex/);
    expect(docs("FEATURES.md")).toContain("Codex or a custom ACP agent (both local, and on your SSH hosts once you turn that on in Settings)");
    // A page that names Claude Code as what runs on a host names the others too.
    for (const page of ["FEATURES.md", "WHY_WAYLODE.md", "launch/MIGRATING_FROM_CONDUCTOR.md", "launch/WHALE_FIELD_GUIDE.md"]) {
      const said = docs(page).match(/Claude Code conversations[^.;|]*SSH hosts/g) ?? [];
      expect(said.length, page).toBeGreaterThan(0);
      for (const sentence of said) {
        expect(sentence, page).toContain("conversations and, once turned on in Settings, Codex and custom ACP agents");
      }
    }
  });

  it("names the same modes the backend allows, so the picker cannot offer one it refuses", () => {
    const rust = read("..", "..", "..", "src-tauri", "src", "mavi", "mod.rs");
    const match = rust.match(/pub\(crate\) const SSH_MODES: \[&str; \d+\] = \[([^\]]*)\];/);
    expect(match, "SSH_MODES in mavi/mod.rs").not.toBeNull();
    const backend = [...(match?.[1] ?? "").matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    expect(backend).toEqual([...MAVI_SSH_MODES]);
  });

  it("passes the thread's placement to every mode picker", () => {
    const picker = read("..", "components", "mavi", "MaviModePicker.svelte");
    expect(picker).toContain("let modes = $derived(maviModesFor(remote));");
    expect(picker).toContain("{#each modes as m (m.id)}");
    expect(picker).not.toContain("{#each MAVI_MODES as m");
    // The thread UI (composer, moved and resume cards) lives in each split pane.
    const view = read("..", "components", "mavi", "MaviPane.svelte");
    expect(read("..", "components", "mavi", "MaviView.svelte")).not.toContain("<MaviModePicker");
    expect(view.match(/remote=\{record\.target\.kind === "ssh"\}/g)?.length).toBe(3);
    // A remote thread saved in bypass is not offered bypass's acknowledgement on resume.
    expect(view).not.toContain('{#if record.mode === "bypass"}');
    expect(view).toContain('{#if record.mode === "bypass" && record.target.kind !== "ssh"}');
    expect(read("..", "components", "mavi", "MaviComposer.svelte")).toContain("{remote}");
    const start = read("..", "components", "mavi", "MaviNewThread.svelte");
    expect(start).toContain('remote={where === "ssh"}');
    // The fallback lives in the one handler that moves a thread to ssh: a mode
    // the remote policy refuses becomes Ask first and drops the bypass ack.
    const choose = start.slice(start.indexOf("function chooseSsh()"));
    expect(choose.slice(0, choose.indexOf("\n  }\n"))).toMatch(
      /where = "ssh";\s+if \(!MAVI_SSH_MODES\.includes\(mode\)\) \{\s+mode = "ask";\s+acknowledged = false;/,
    );
    expect(start).toContain("onclick={chooseSsh}");
    // chooseSsh is the only place a thread moves to ssh: a second assignment
    // (a draft restore, say) would skip the Ask-first fallback above.
    expect(start.match(/where = "ssh"/g)).toHaveLength(1);
  });
});
