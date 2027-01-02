// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { readCommandsSource } from "./commands-source";

const source = readCommandsSource();

function functionSource(name: string): string {
  const start = source.indexOf(`pub async fn ${name}(`);
  expect(start, `${name} must exist`).toBeGreaterThanOrEqual(0);
  const end = source.indexOf("\n}\n", start);
  expect(end, `${name} must have a closed body`).toBeGreaterThan(start);
  return source.slice(start, end);
}

/**
 * Every command whose return type is `Guarded<T>` or `GuardedOp<T>`.
 *
 * DERIVED, not listed. The previous version of this contract named five
 * commands by hand, so the eighteen added since were covered by nothing and a
 * new mutation shipped without a gate would have passed. `Guarded<T>` exists
 * precisely to carry a policy verdict to the UI, so returning it IS the
 * declaration that this command mutates and must be judged — which makes it
 * the right thing to enumerate from.
 */
function guardedCommands(): string[] {
  const found = [
    ...source.matchAll(/pub async fn (cmd_\w+)\([^)]*\)\s*->\s*Result<Guarded(?:Op)?</gs),
  ].map((match) => match[1]);
  return [...new Set(found)];
}

describe("native mutation policy contract", () => {
  it("finds the guarded command set at all", () => {
    // A regex that silently matches nothing would make every assertion below
    // vacuously true — the exact way a contract test rots into decoration.
    const commands = guardedCommands();
    expect(commands.length).toBeGreaterThan(30);
    for (const anchor of ["cmd_commit", "cmd_push", "cmd_reset", "cmd_stash_action"]) {
      expect(commands, `${anchor} must be among the guarded commands`).toContain(anchor);
    }
  });

  it("routes every policy-carrying command through the write gate", () => {
    for (const name of guardedCommands()) {
      let body = functionSource(name);
      // A command that hands its body to a named sync delegate (so the gate
      // is testable without the async runtime) is judged by that delegate's
      // body, which must itself call the gate: `docs_rename_guarded` judges
      // the move and every path the rename writes.
      const delegate = /\b(docs_rename_guarded)\(/.exec(body)?.[1];
      if (delegate) {
        const start = source.indexOf(`fn ${delegate}(`);
        expect(start, `${name} delegates to ${delegate}, which must exist`).toBeGreaterThanOrEqual(0);
        body = source.slice(start, source.indexOf("\n}\n", start));
        // Each rewritten path is judged on its own path: one at a time, or as
        // one batch of per-path verdicts (`guard_files`), every one recorded.
        const perPath = body.includes('guard_file(repo_path, path, "modify")')
          || (body.includes('guard_files(repo_path, &rewrites, "modify")') && /for verdict in guard_files\([^)]*\)\?\s*\{\s*fold\.record\(verdict\)/.test(body));
        expect(perPath, `${delegate} must judge each path it rewrites`).toBe(true);
      }
      // `guard` judges a rendered command line; `guard_file` judges a path.
      // Both are the canonical harness entry points; anything else is a
      // command that reports a verdict it never actually obtained.
      // `guard_move` is the move delegate: it judges a MovePlan with exactly
      // those two, which the next test pins so it cannot become a bypass.
      // `guard_background` is the same gate for a command nobody clicked (the
      // auto-fetch timer); the next-but-one test pins that it is a real call.
      // `save_file` is the editor save the app shares with the native window; a
      // test below pins that it asks `guard_file` before it writes.
      // `guard_argv` is `guard` for the words a gate closure was handed, pinned
      // the same way below. It is called, or passed as the gate itself.
      // `guard_confirmed_pr_line` is `guard` for a pull request line a person
      // confirmed, with or without a ticket; pinned below too.
      const judged = body.includes("guard(") || /\bguard_argv\(|&guard_argv\b/.test(body) || body.includes("guard_file(") || body.includes("guard_move(")
        || body.includes("guard_background(") || body.includes("save_file(")
        || body.includes("guard_confirmed_pr_line(");
      expect(judged, `${name} returns Guarded<..> but never calls the write gate`).toBe(true);
    }
  });

  it("keeps the move delegate a real gate call for both kinds of move", () => {
    const start = source.indexOf("fn guard_move(");
    expect(start).toBeGreaterThanOrEqual(0);
    const body = source.slice(start, source.indexOf("\n}\n", start));
    expect(body).toContain("guard(repo_path, &refs)");
    expect(body).toContain('guard_file(repo_path, from, "delete")');
    expect(body).toContain('guard_file(repo_path, to, "modify")');
  });

  it("keeps the shared editor save judged before it writes", () => {
    const engine = readFileSync("src-tauri/src/engine/file_save.rs", "utf8");
    const start = engine.indexOf("pub fn save_file(");
    expect(start).toBeGreaterThanOrEqual(0);
    const body = engine.slice(start, engine.indexOf("\n}\n", start));
    const judged = body.indexOf('guard_file(repo_path, file_path, "modify")?');
    expect(judged).toBeGreaterThanOrEqual(0);
    for (const writer of ["sandbox_overwrite_edited_text", "sandbox_save_edited_text"]) {
      expect(body.indexOf(writer), `${writer} runs after the gate`).toBeGreaterThan(judged);
    }
  });

  it("keeps the gate-closure delegate a real gate call on the whole line", () => {
    const start = source.indexOf("fn guard_argv(");
    expect(start).toBeGreaterThanOrEqual(0);
    const body = source.slice(start, source.indexOf("\n}\n", start));
    expect(body).toContain("app_route().guard(repo_path, argv)");
    // The route judges the whole line and turns a refusal into an error.
    const route = readFileSync("src-tauri/src/harness/host_route.rs", "utf8");
    const at = route.indexOf("pub(crate) fn guard(\n");
    expect(at).toBeGreaterThanOrEqual(0);
    const judged = route.slice(at, route.indexOf("\n    }\n", at));
    expect(judged).toMatch(
      /let verdict = super::judge_marked\(\s*repo_path,\s*argv\.root\(repo_path\)\?,\s*&argv\.full\(\),/,
    );
    expect(judged).toContain("super::gated(verdict)");
  });

  it("keeps the confirmed pull request delegate a real gate call on both ways out", () => {
    const start = source.indexOf("fn guard_confirmed_pr_line(");
    expect(start).toBeGreaterThanOrEqual(0);
    const body = source.slice(start, source.indexOf("\n}\n", start));
    // The only ways out: a gate's answer, or the error of a ticket not signed.
    expect(body.match(/\breturn\b[^;]*;/g)).toEqual(["return guard_with_ticket(repo_path, words, &ticket);"]);
    expect(body.trimEnd().endsWith("\n    guard(repo_path, words)")).toBe(true);
    const at = source.indexOf("fn guard_with_ticket(");
    expect(at).toBeGreaterThanOrEqual(0);
    expect(source.slice(at, source.indexOf("\n}\n", at)))
      .toContain("crate::harness::guard_ticketed_command_naming_rule(repo_path, argv, Some(ticket))");
  });

  it("keeps the background delegate a real gate call", () => {
    const start = source.indexOf("fn guard_background(");
    expect(start).toBeGreaterThanOrEqual(0);
    const body = source.slice(start, source.indexOf("\n}\n", start));
    expect(body).toContain("crate::harness::guard_command(repo_path, argv)");
  });

  it("keeps the historically hand-listed commands covered", () => {
    // Regression guard for the derivation itself: these were the whole
    // contract before it was derived, so losing them means the regex broke.
    const commands = guardedCommands();
    for (const name of [
      "cmd_stage_file",
      "cmd_unstage_file",
      "cmd_fetch",
      "cmd_stash_save",
      "cmd_forge_post_note",
      "cmd_github_set_default_remote",
    ]) {
      expect(commands).toContain(name);
      expect(functionSource(name)).toMatch(/\bguard(?:_argv)?\(/);
    }
  });
});
