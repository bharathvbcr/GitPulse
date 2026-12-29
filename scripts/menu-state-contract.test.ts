// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  FOCUS_AGENT_PREFIX,
  MENU_ACTION_IDS,
  MENU_LIMITS,
  MENU_TONES,
  MENU_WATCH_STATUSES,
  RECENT_PREFIX,
  REFUSED_ID_MAX_CHARS,
  REPOSITORY_PREFIX,
  TRAY_SUMMARY_IDS,
  isCheckable,
  menuStateProblem,
  refusedIdDisplay,
} from "../src/lib/desktop/menuContract";
import type { MenuState } from "../src/lib/desktop/menuState";

/**
 * `menuContract.ts` restates, in TypeScript, the rules `MenuState::validate`
 * enforces in Rust. That mirror is what lets the frontend suite prove
 * `buildMenuState` is total — but a mirror nobody checks is worse than none,
 * because it keeps passing after the original moves and hands back false
 * confidence about the exact payload the app is wedging itself on.
 *
 * So the Rust source is the input here: every ceiling, enum, action id and
 * refusal message is read out of state.rs and actions.rs and compared with the
 * mirror. Drift on either side fails, and the failure names the value.
 */
const state = readFileSync(new URL("../src-tauri/src/desktop/state.rs", import.meta.url), "utf8");
const actions = readFileSync(new URL("../src-tauri/src/desktop/actions.rs", import.meta.url), "utf8");
const mirror = readFileSync(new URL("../src/lib/desktop/menuContract.ts", import.meta.url), "utf8");

/** `pub const NAME: &str = "value";` — the vocabulary both halves share. */
const CONSTANTS = new Map(
  [...actions.matchAll(/pub const ([A-Z][A-Z0-9_]*): &str = "([^"]*)";/g)].map(
    (match) => [match[1] as string, match[2] as string] as const,
  ),
);

function constant(name: string): string {
  const value = CONSTANTS.get(name);
  expect(value, `actions.rs has no const ${name}`).toBeDefined();
  return value as string;
}

describe("the frontend mirror matches MenuState::validate", () => {
  it("reads a state.rs that still has the shapes this test parses", () => {
    // Guards every regex below against passing vacuously on a renamed file.
    expect(CONSTANTS.size).toBeGreaterThan(40);
    expect(state).toContain("pub fn validate(&self) -> Result<(), String>");
    expect(state).toContain("pub fn checkable(id: &str) -> bool");
  });

  it("agrees on every entry-count ceiling", () => {
    const ceiling = (field: string) => {
      const found = state.match(new RegExp(`self\\.${field}\\.len\\(\\) > (\\d[\\d_]*)`));
      expect(found, `state.rs no longer bounds ${field}`).not.toBeNull();
      return Number((found as RegExpMatchArray)[1].replace(/_/g, ""));
    };
    expect(MENU_LIMITS.enabled).toBe(ceiling("enabled"));
    expect(MENU_LIMITS.checked).toBe(ceiling("checked"));
    expect(MENU_LIMITS.labels).toBe(ceiling("labels"));
    expect(MENU_LIMITS.repositories).toBe(ceiling("repositories"));
    expect(MENU_LIMITS.trayDetails).toBe(ceiling("tray_details"));
  });

  it("agrees on every text and count ceiling", () => {
    // 2048 bytes is spelled once per field; the mirror applies one constant, so
    // it is only correct while every spelling in Rust says the same number.
    const texts = [...state.matchAll(/\.len\(\) > (\d[\d_]*)/g)]
      .map((match) => Number(match[1].replace(/_/g, "")))
      .filter((value) => value === MENU_LIMITS.text || value === MENU_LIMITS.path);
    expect(texts.filter((value) => value === MENU_LIMITS.text).length).toBeGreaterThanOrEqual(5);
    expect(texts.filter((value) => value === MENU_LIMITS.path).length).toBeGreaterThanOrEqual(2);
    expect(state).toContain(`chars().count() > ${MENU_LIMITS.trayTitleChars}`);
    const counts = [...state.matchAll(/is_some_and\(\|n\| n > (\d[\d_]*)\)/g)].map((match) =>
      Number(match[1].replace(/_/g, "")),
    );
    expect(counts).toEqual([MENU_LIMITS.count, MENU_LIMITS.count]);
    // The agent ceiling is named once and applied by name, so both the constant
    // and its use in validate() are read: a ceiling nobody checks is no ceiling.
    const agents = state.match(/pub const MAX_AGENTS_WAITING: u32 = (\d[\d_]*);/);
    expect(agents, "state.rs no longer names MAX_AGENTS_WAITING").not.toBeNull();
    expect(state).toContain("self.agents_waiting > MAX_AGENTS_WAITING");
    expect(MENU_LIMITS.agentsWaiting).toBe(Number((agents as RegExpMatchArray)[1].replace(/_/g, "")));

    const requests = state.match(/pub const MAX_MENU_AGENT_REQUESTS: usize = (\d[\d_]*);/);
    expect(requests, "state.rs no longer names MAX_MENU_AGENT_REQUESTS").not.toBeNull();
    expect(state).toContain("self.agent_requests.len() > MAX_MENU_AGENT_REQUESTS");
    expect(MENU_LIMITS.agentRequests).toBe(Number((requests as RegExpMatchArray)[1].replace(/_/g, "")));

    const idBytes = state.match(/pub const MAX_AGENT_REQUEST_ID_BYTES: usize = (\d[\d_]*);/);
    expect(idBytes, "state.rs no longer names MAX_AGENT_REQUEST_ID_BYTES").not.toBeNull();
    expect(state).toContain("req.id.len() > MAX_AGENT_REQUEST_ID_BYTES");
    expect(MENU_LIMITS.agentRequestIdBytes).toBe(Number((idBytes as RegExpMatchArray)[1].replace(/_/g, "")));
  });

  it("lets an older renderer omit the agent count and request fields", () => {
    // A renderer built before these fields existed omits them; serde must
    // default them rather than refuse the payload and freeze the menu.
    const field = state.slice(state.indexOf("pub struct MenuState"), state.indexOf("impl Default for MenuState"));
    expect(field).toMatch(/#\[serde\(default\)\]\s*(?:\/\/\/[^\n]*\n\s*)*pub agents_waiting: u32,/);
    expect(field).toMatch(/#\[serde\(default\)\]\s*(?:\/\/\/[^\n]*\n\s*)*pub agent_requests: Vec<MenuAgentRequest>,/);
    expect(field).toMatch(/#\[serde\(default\)\]\s*(?:\/\/\/[^\n]*\n\s*)*pub agent_requests_hidden: u32,/);
    expect(field).toMatch(/#\[serde\(default\)\]\s*(?:\/\/\/[^\n]*\n\s*)*pub agents_running: u32,/);
    expect(field).toMatch(/#\[serde\(default\)\]\s*(?:\/\/\/[^\n]*\n\s*)*pub agents_informational: u32,/);
  });

  it("agrees on the status-card enums", () => {
    const variants = (field: string) => {
      const found = state.match(new RegExp(`self\\.status\\.${field}\\.as_str\\(\\),([^)]*)\\)`));
      expect(found, `state.rs no longer constrains status.${field}`).not.toBeNull();
      return [...(found as RegExpMatchArray)[1].matchAll(/"([^"]*)"/g)].map((match) => match[1]);
    };
    expect([...MENU_TONES]).toEqual(variants("tone"));
    expect([...MENU_WATCH_STATUSES]).toEqual(variants("watch_status"));
  });

  it("agrees on the actions the tray summary may invoke", () => {
    // The alternatives follow `as_str(),` one per line, until the line that
    // closes the `matches!` (`)`, or `))` where the negation wraps it).
    const lines = state.slice(state.indexOf("self.tray_summary.id.as_str(),")).split("\n").slice(1);
    const end = lines.findIndex((line) => /^\)+$/.test(line.trim()));
    expect(end, "the tray-summary matches! no longer closes on its own line").toBeGreaterThan(0);
    const listed = [...lines.slice(0, end).join("\n").matchAll(/"([^"]*)"|actions::([A-Z_]+)/g)].map(
      (match) => (match[1] !== undefined ? match[1] : constant(match[2] as string)),
    );
    expect(listed).toHaveLength(TRAY_SUMMARY_IDS.length);
    expect([...TRAY_SUMMARY_IDS].sort()).toEqual(listed.sort());
  });

  it("agrees on the path-carrying prefixes", () => {
    expect(REPOSITORY_PREFIX).toBe(constant("REPOSITORY_PREFIX"));
    expect(RECENT_PREFIX).toBe(constant("RECENT_PREFIX"));
    expect(FOCUS_AGENT_PREFIX).toBe(constant("FOCUS_AGENT_PREFIX"));
  });

  it("lists exactly the actions NativeAction::parse resolves without a path", () => {
    // `known` in validate() accepts an id only when it parses AND carries no
    // path, so the mirror's vocabulary has to be the parse table minus the two
    // path-carrying arms and minus the ids that deliberately parse to None.
    const parse = actions.slice(actions.indexOf("pub fn parse(id: &str)"), actions.indexOf("pub fn event_id"));
    const arms = [...parse.matchAll(/^\s{12}([A-Z][A-Z0-9_]*) => Self::/gm)].map((match) =>
      constant(match[1] as string),
    );
    expect(arms.length).toBeGreaterThan(40);
    expect([...MENU_ACTION_IDS].sort()).toEqual(arms.sort());
    // The arms the mirror must not carry, for the reasons validate() excludes them.
    expect(parse).toContain("RECENT_EMPTY => return None");
    expect(MENU_ACTION_IDS).not.toContain(constant("RECENT_EMPTY"));
    expect(MENU_ACTION_IDS).not.toContain(constant("ACTIVATE_REPO"));
    expect(MENU_ACTION_IDS).not.toContain(constant("OPEN_RECENT"));
    expect(MENU_ACTION_IDS).not.toContain(constant("FOCUS_AGENT"));
  });

  it("agrees on which ids carry a checkmark", () => {
    const body = state.slice(state.indexOf("pub fn checkable(id: &str) -> bool"));
    const prefixes = [...body.slice(0, body.indexOf("matches!")).matchAll(/starts_with\((?:"([^"]*)"|actions::([A-Z_]+))\)/g)]
      .map((match) => (match[1] !== undefined ? match[1] : constant(match[2] as string)));
    expect(prefixes).toEqual(["tab-", "section:", REPOSITORY_PREFIX]);
    for (const prefix of prefixes) expect(isCheckable(`${prefix}anything`)).toBe(true);

    const listed = [...body.slice(body.indexOf("matches!"), body.indexOf("}\n")).matchAll(/actions::([A-Z_]+)/g)]
      .map((match) => constant(match[1] as string));
    expect(listed).toEqual(["theme-system", "theme-light", "theme-dark", "fleet", "agents", "terminal-dock"]);
    for (const id of listed) expect(isCheckable(id)).toBe(true);
    for (const id of ["fetch", "push", "open", "refresh", "check-updates"]) {
      expect(isCheckable(id), `${id} must not be checkable`).toBe(false);
    }
  });

  it("returns the same refusal messages Rust does", () => {
    // The unknown-action refusal names its id, so it is built from a constant
    // on each side rather than spelled inline; read both constants in.
    const rustUnknown = /pub const UNKNOWN_ACTION_ERROR: &str = "([^"]+)";/.exec(state)?.[1];
    const tsUnknown = /export const UNKNOWN_ACTION_ERROR = "([^"]+)";/.exec(mirror)?.[1];
    expect(rustUnknown, "state.rs no longer names UNKNOWN_ACTION_ERROR").toBeDefined();
    expect(state.replace(/\s+/g, "")).toContain(
      'returnErr(format!("{UNKNOWN_ACTION_ERROR}:{}",refused_id_display(id)));',
    );
    expect(mirror).toContain("return `${UNKNOWN_ACTION_ERROR}: ${refusedIdDisplay(unknown)}`;");
    const rust = [
      ...[...state.slice(state.indexOf("pub fn validate")).matchAll(/return Err\("([^"]+)"\.into\(\)\)/g)]
        .map((match) => match[1] as string),
      rustUnknown as string,
    ];
    const typescript = [
      ...[...mirror.matchAll(/^\s*return "([^"]+)";$/gm)].map((match) => match[1] as string),
      tsUnknown as string,
    ];
    expect(rust.length).toBeGreaterThanOrEqual(6);
    expect(new Set(typescript)).toEqual(new Set(rust));
    // The message the shipped build reported, kept spelled the same on both
    // sides so a diagnostic can still be traced to the branch that raised it.
    expect(rust).toContain("Native menu active repository does not match its path");
  });

  it("shows a refused id the way Rust does", () => {
    const max = /pub const REFUSED_ID_MAX_CHARS: usize = (\d+);/.exec(state)?.[1];
    expect(max, "state.rs no longer names REFUSED_ID_MAX_CHARS").toBeDefined();
    expect(REFUSED_ID_MAX_CHARS).toBe(Number(max));
    // Rust's rule: chars().take(MAX), each `char::is_control` (Cc) → U+FFFD.
    expect(state).toContain(".take(REFUSED_ID_MAX_CHARS)");
    expect(state).toContain("if c.is_control() { '\\u{FFFD}' } else { c }");
    expect(refusedIdDisplay("section:insights:health")).toBe("section:insights:health");
    expect(refusedIdDisplay("x\ny\u0085z")).toBe("x\uFFFDy\uFFFDz");
    // Code points, not UTF-16 units: an astral character counts once, as in Rust.
    const astral = "😀".repeat(REFUSED_ID_MAX_CHARS + 5);
    expect(Array.from(refusedIdDisplay(astral))).toHaveLength(REFUSED_ID_MAX_CHARS);
  });

  it("still refuses what Rust refuses", () => {
    const valid: MenuState = {
      enabled: ["open"],
      checked: ["theme-system"],
      labels: [],
      repositories: [{ path: "/r/a", label: "a", active: true, changed: 1, conflicts: null, busy: false }],
      repositoriesHidden: 0,
      activePath: "/r/a",
      showStatusIcon: false,
      hideDockWhenClosed: true,
      trayTitle: null,
      trayDetails: [],
      traySummary: { id: "open", text: "Open a repository…" },
      trayDetail: "Waylode",
      agentsWaiting: 0,
      agentRequests: [],
      agentRequestsHidden: 0,
      agentsRunning: 0,
      agentsInformational: 0,
      status: {
        repository: "Waylode", branch: "", changed: null, staged: null, conflicts: null,
        ahead: null, behind: null, upstream: null, headline: "Your work, at a glance",
        tone: "neutral", primaryLabel: "Open repository", watchStatus: "unknown",
        reduceMotion: false, stashes: null, operation: null, activity: null,
        elsewhere: 0, fetchedAt: null,
      },
    };
    expect(menuStateProblem(structuredClone(valid))).toBeNull();

    const broken = <T>(mutate: (draft: MenuState) => T) => {
      const draft = structuredClone(valid);
      mutate(draft);
      return menuStateProblem(draft);
    };
    expect(broken((draft) => (draft.repositories[0].active = false))).toBe(
      "Native menu active repository does not match its path",
    );
    // Rust checks each row before it checks the pointer, so a pointer at a
    // repository the switcher does not list is only reported as "missing" once
    // no row claims to be the active one.
    expect(
      broken((draft) => {
        draft.repositories[0].active = false;
        draft.activePath = "/r/missing";
      }),
    ).toBe("Native menu active repository is missing from the switcher");
    expect(broken((draft) => draft.repositories.push({ ...draft.repositories[0], active: false })))
      .toBe("Native menu state contains an invalid repository");
    expect(broken((draft) => (draft.repositories[0].changed = MENU_LIMITS.count + 1))).toBe(
      "Native menu repository counts exceed their limit",
    );
    // A hidden count under a switcher with room left is a dropped list
    // posing as a summary; Rust refuses it, and so does the mirror.
    expect(broken((draft) => (draft.repositoriesHidden = 3))).toBe(
      "Native menu state exceeds its entry limit",
    );
    expect(broken((draft) => (draft.repositoriesHidden = -1))).toBe(
      "Native menu state exceeds its entry limit",
    );
    expect(broken((draft) => draft.enabled.push("not-an-action"))).toBe(
      "Native menu state contains an unknown action: not-an-action",
    );
    expect(broken((draft) => draft.checked.push("fetch"))).toBe(
      "Native menu state contains an unknown action: fetch",
    );
    expect(broken((draft) => (draft.traySummary.id = "fetch"))).toBe(
      "Native menu state contains an unknown action: fetch",
    );
    // Labels are sent for disabled items too, so an id can be unknown there alone.
    expect(broken((draft) => draft.labels.push({ id: "not-an-action", text: "a" }))).toBe(
      "Native menu state contains an unknown action: not-an-action",
    );
    expect(broken((draft) => (draft.accelerators = { "z-unknown": "Cmd+Z", "a-unknown": "Cmd+A" }))).toBe(
      "Native menu state contains an unknown action: a-unknown",
    );
    expect(broken((draft) => (draft.accelerators = { fetch: "" }))).toBe(
      "Native menu accelerator override is invalid",
    );
    expect(broken((draft) => draft.labels.push({ id: "fetch", text: "a" }, { id: "fetch", text: "b" }))).toBe(
      "Native menu state contains an invalid label",
    );
    expect(broken((draft) => (draft.agentsWaiting = MENU_LIMITS.agentsWaiting + 1))).toBe(
      "Native menu agent count exceeds its limit",
    );
    expect(broken((draft) => (draft.agentsRunning = MENU_LIMITS.agentsWaiting + 1))).toBe(
      "Native menu agent count exceeds its limit",
    );
    expect(broken((draft) => (draft.agentsInformational = MENU_LIMITS.agentsWaiting + 1))).toBe(
      "Native menu agent count exceeds its limit",
    );
    expect(broken((draft) => (draft.agentRequestsHidden = 1))).toBe(
      "Native menu state exceeds its entry limit",
    );
    const req = {
      id: "term:1",
      source: "terminal" as const,
      provider: "claude" as const,
      agentLabel: "Claude",
      repoLabel: "GitPulse",
      repoPath: "/r/a",
      urgency: "blocking" as const,
      reason: "Needs your permission",
      detail: null,
      atMs: 1,
    };
    expect(broken((draft) => draft.agentRequests.push({ ...req }, { ...req }))).toBe(
      "Native menu state contains an invalid agent request",
    );
    expect(broken((draft) => draft.agentRequests.push({ ...req, id: "" }))).toBe(
      "Native menu state contains an invalid agent request",
    );
    expect(broken((draft) => draft.agentRequests.push({ ...req, urgency: "action_needed" as never }))).toBe(
      "Native menu state contains an invalid agent request",
    );
    expect(broken((draft) => draft.agentRequests.push({ ...req, detail: "d".repeat(MENU_LIMITS.text + 1) }))).toBe(
      "Native menu state contains an invalid agent request",
    );
    expect(broken((draft) => draft.agentRequests.push({ ...req, repoPath: "p".repeat(MENU_LIMITS.path + 1) }))).toBe(
      "Native menu state contains an invalid agent request",
    );
    expect(broken((draft) => (draft.status.tone = "excited"))).toBe("Invalid status card presentation");
    expect(broken((draft) => (draft.status.watchStatus = "wedged"))).toBe("Invalid status card presentation");
    expect(broken((draft) => (draft.trayDetails = Array(MENU_LIMITS.trayDetails + 1).fill("row")))).toBe(
      "Native menu text exceeds its limit",
    );
    expect(broken((draft) => (draft.trayTitle = "x".repeat(MENU_LIMITS.trayTitleChars + 1)))).toBe(
      "Native menu text exceeds its limit",
    );
    // Rust counts bytes, not UTF-16 units: 2048 astral characters are 2048
    // JavaScript lengths and 8192 bytes, and only the byte count is refused.
    expect(broken((draft) => (draft.status.headline = "\u{1f600}".repeat(MENU_LIMITS.text / 2)))).toBe(
      "Invalid status card presentation",
    );
  });
});
