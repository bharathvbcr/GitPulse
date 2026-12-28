// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

/**
 * What the documentation, the skills and the specification say about who can
 * grant repository trust, and what an inert repository admits, must match the
 * behaviour in `src-tauri/src/repository_trust*`, `trust_cli.rs` and the
 * headless binaries. The Rust side has its own tests; nothing else compares
 * the prose to it, and the prose is what a person on a remote host reads
 * before they decide what an agent may do.
 *
 * On base 5f181a0b9 22 of the 25 assertions here fail (the inert sentence, 'no
 * Linux build is published' and the help-pointer test pass); each one names the
 * claim it keeps true.
 */
const root = path.resolve(__dirname, "..");
const raw = (relative: string) => readFileSync(path.join(root, relative), "utf8");
/** Prose is wrapped at 80 columns: compare it with its line breaks folded away. */
const read = (relative: string) => raw(relative).replace(/\s+/g, " ");

/** Text a person reads: docs, README, wiki, marketing. */
const PUBLIC_DOCS = [
  "README.md",
  "docs/FEATURES.md",
  "docs/ONBOARDING.md",
  "docs/WHY_WAYLODE.md",
  "docs/AGENTS_GUIDE.md",
  "docs/CLOUD_SESSIONS.md",
  "docs/launch/WHALE_FIELD_GUIDE.md",
  "wiki/Security.md",
  "wiki/Home.md",
];

/** Text an agent reads: it must never be handed the flag that skips the terminal. */
const AGENT_TEXT = [
  "AGENTS.md",
  "CLAUDE.md",
  "plugins/waylode/skills/tasks/SKILL.md",
  "plugins/waylode/skills/insights/SKILL.md",
  "plugins/waylode/skills/a2a/SKILL.md",
  "plugins/waylode/skills/collisions/SKILL.md",
  "docs/CLOUD_SESSIONS.md",
  "scripts/cloud/session-start.sh",
  "scripts/cloud/setup.sh",
];

describe("who can grant trust", () => {
  it("says only the grant forms are refused under an agent marker; list and revoke are not gated", () => {
    // trust_cli.rs gates `interactive_gate` on the two grant paths only; `--list`, `--revoke` and
    // `--revoke --folder` go straight through. The security text must not say otherwise.
    const security = read("docs/SECURITY.md");
    expect(security).not.toMatch(/Every form/);
    expect(security).toMatch(/Every grant form/);
    expect(security).toMatch(/`--list` and `--revoke \[--folder\]` are not gated/);
    for (const file of ["docs/AGENTS_GUIDE.md", "docs/CLOUD_SESSIONS.md", "CHANGELOG.md"]) {
      expect(read(file), file).toMatch(/`--list` and `--revoke` (do not|are not gated)/);
    }
  });

  it("no text calls trust desktop-only: the headless build has `waylode-mcp trust`", () => {
    for (const file of [...PUBLIC_DOCS, "AGENTS.md", "CLAUDE.md", "scripts/cloud/setup.sh", "scripts/cloud/session-start.sh"]) {
      const text = read(file);
      expect(text, file).not.toMatch(/desktop-only[^.|\n]{0,60}trust/i);
      expect(text, file).not.toMatch(/desktop-only authority/i);
      expect(text, file).not.toMatch(/only the desktop (ui )?can grant/i);
      expect(text, file).not.toMatch(/trusted once in the desktop app/i);
      expect(text, file).not.toMatch(/has not trusted\.|trust grant is\s+made in the desktop app/i);
    }
  });

  it("AGENTS.md and CLAUDE.md carry the same trust sentence and name every way in", () => {
    // Not whole-file equality: either file may carry unrelated edits of its own.
    const sentence = (text: string) => /`waylode-mcp` refuses a repository[\s\S]*?Never run `waylode-mcp trust` yourself\./.exec(text)?.[0];
    const agents = read("AGENTS.md");
    expect(sentence(agents), "AGENTS.md trust sentence").toBeDefined();
    expect(sentence(read("CLAUDE.md"))).toBe(sentence(agents));
    expect(agents).toMatch(/inside a trusted folder/);
    expect(agents).toMatch(/inert/);
    expect(agents).toMatch(/`waylode-mcp trust <path>`/);
  });

  it("an agent is never handed `--yes`, and is told not to run `trust` at all", () => {
    for (const file of AGENT_TEXT) expect(read(file), file).not.toMatch(/--yes/);
    for (const file of ["plugins/waylode/skills/tasks/SKILL.md", "plugins/waylode/skills/insights/SKILL.md"]) {
      expect(read(file), file).toMatch(/never run `waylode-mcp trust`/);
    }
  });

  it("SECURITY.md says the trust command is the headless build's and what --yes does under an agent", () => {
    const security = read("docs/SECURITY.md");
    expect(security).toMatch(/exists only in the headless build/);
    expect(security).toMatch(/refuses[^.]*inside an agent session|refused inside an agent session/);
    expect(security).toMatch(/speed bump/);
    expect(security).toMatch(/not who made it/);
    expect(security).toMatch(/--yes --folder/);
  });

  it("the public docs scope the absolutes by build", () => {
    for (const file of ["README.md", "wiki/Security.md", "docs/ONBOARDING.md"]) {
      const text = read(file);
      expect(text, file).toMatch(/waylode-mcp trust/);
      expect(text, file).toMatch(/never grants|cannot grant|never grant/);
    }
    expect(read("docs/ONBOARDING.md")).toMatch(/Person-only authority/);
  });
});

describe("what is Developer ID signed", () => {
  it("is named by artifact, and the headless archives are excluded", () => {
    const onboarding = read("docs/ONBOARDING.md");
    expect(onboarding).toContain("the release app, DMG and `.pkg` are Developer ID signed and notarized by Apple.");
    expect(onboarding).toContain("The macOS programs in the `waylode-cli-*` and `waylode-suite-*` archives are not Developer ID signed.");
    expect(onboarding).not.toMatch(/Release builds from \S+ on are Developer ID signed/);
  });
});

describe("what an inert repository admits", () => {
  const security = read("docs/SECURITY.md");
  const inert = security.slice(security.indexOf("**Inert admission.**"), security.indexOf("**Trusted folder.**"));

  it("keeps the sentence the app and the scope contract pin", () => {
    expect(security.toLowerCase()).toContain("allowed automatically: nothing in its git setup runs code");
  });

  it("lists what is admitted and what is not, naming the tools that surprise", () => {
    expect(inert.length).toBeGreaterThan(200);
    for (const tool of [
      "waylode_list_tasks",
      "waylode_get_task",
      "waylode_agent_peers",
      "waylode_agent_peek",
      "waylode_agent_status",
      "waylode_stack_info",
      "waylode_task_view",
    ]) {
      expect(inert, tool).toContain(tool);
    }
    expect(inert).toMatch(/Unix only|Unix-only/);
    expect(inert).toMatch(/\.gitmodules/);
  });

  it("names every read tool the code's own sweep says an inert repository still refuses", () => {
    // `admission_tests.rs` owns the list (`NEEDS_APPROVAL`) and a sweep over every advertised read
    // tool keeps it true; the document must name each entry, so a tool added to that list is a
    // documentation change too. A missing file fails: a rename must update this test, not skip it.
    const file = "src-tauri/src/repository_trust/admission_tests.rs";
    expect(existsSync(path.join(root, file)), `${file} moved: update this test`).toBe(true);
    const listed = /const NEEDS_APPROVAL: &\[&str\] = &\[([^\]]*)\]/.exec(raw(file))?.[1];
    expect(listed, "NEEDS_APPROVAL not found").toBeDefined();
    const names = [...listed!.matchAll(/"([a-z_]+)"/g)].map((match) => match[1]);
    expect(names.length).toBeGreaterThan(0);
    for (const name of names) expect(inert, name).toContain(name);
  });

  it("says the task reads answer 'no board' before the trust check on a host with no board", () => {
    expect(inert).toMatch(/no board/);
  });

  it("no doc says the task board's reads answer on an inert repository", () => {
    for (const file of ["docs/AGENTS_GUIDE.md", "docs/FEATURES.md"]) {
      expect(read(file), file).toMatch(/not the task board|task board, reads included/);
    }
    expect(read("plugins/waylode/skills/tasks/SKILL.md")).toMatch(/Every task tool, reads included/);
  });
});

describe("trusted folders and the private-group rule", () => {
  const security = read("docs/SECURITY.md");

  it("SECURITY.md states the ownership rules and the Linux private-group rule with its limits", () => {
    expect(security).toMatch(/another account owns/);
    expect(security).toMatch(/user private group|user-private group/);
    expect(security).toMatch(/30 seconds/);
    expect(security).toMatch(/every platform other than Linux/);
    expect(security).toMatch(/Directory Services/);
    expect(security).toMatch(/directory service/);
    expect(security).toMatch(/REPOSITORY_DIRECTORY_IS_SHARED/);
  });

  it("the refusal text is documented: the parent-folder offer and the folder refusals", () => {
    expect(security).toMatch(/trust --folder <parent>|Trust <parent folder>/);
    expect(security).toMatch(/only a later explicit grant of that repository ends it/i);
  });
});

describe("the kickoff outcome list", () => {
  it("covers every value the spawn_outcome description in the MCP schema names", () => {
    const schema = raw("src-tauri/src/mcp/mod.rs");
    const start = schema.indexOf("What the Waylode app answered to the spawn request");
    expect(start).toBeGreaterThan(0);
    const description = schema.slice(start, schema.indexOf("None of these proves a process is running", start));
    const outcomes = [...new Set(description.match(/\b[a-z]+(?:_[a-z]+)+\b/g) ?? [])];
    expect(outcomes).toContain("no_desktop_on_host");
    expect(outcomes.length).toBeGreaterThanOrEqual(5);
    for (const file of ["docs/AGENTS_GUIDE.md", "plugins/waylode/skills/a2a/SKILL.md"]) {
      for (const outcome of outcomes) expect(read(file), `${file}: ${outcome}`).toContain(outcome);
    }
  });

  it("names no_desktop_on_host as a spawn that will never start", () => {
    for (const file of ["docs/AGENTS_GUIDE.md", "plugins/waylode/skills/a2a/SKILL.md"]) {
      expect(read(file), file).toMatch(/no_desktop_on_host/);
    }
    expect(read("plugins/waylode/skills/a2a/SKILL.md")).toMatch(/no_desktop_on_host[^.]*never start/);
  });
});

describe("cloud and SSH text", () => {
  const cloud = read("docs/CLOUD_SESSIONS.md");

  it("keeps 'no Linux build is published' and never offers a Linux download", () => {
    expect(cloud).toMatch(/no Linux build is published/);
    for (const file of [...PUBLIC_DOCS, "AGENTS.md", "scripts/cloud/setup.sh"]) {
      expect(read(file), file).not.toMatch(/Linux (build )?(is )?(supported|download)/i);
    }
  });

  it("documents the headless host path, marked manual and unpublished", () => {
    expect(cloud).toMatch(/Headless host \(build from source, unpublished\)/);
    expect(cloud).toMatch(/--no-default-features --bin waylode-hook --bin waylode-mcp --bin wayloded --bin waylode-ptyd/);
    expect(cloud).toMatch(/waylode-mcp trust/);
    expect(cloud).toMatch(/GITPULSE_SESSION_BOOTSTRAP=1/);
  });

  it("the documented build line names every Cargo.toml bin that does not require the gui feature", () => {
    // The document lists every binary that does not require the `gui` feature (five, with `wl`).
    const manifest = read("src-tauri/Cargo.toml");
    const gated = [...manifest.matchAll(/\[\[bin\]\]\s*name = "([^"]+)"(?:(?!\[\[bin\]\])[\s\S])*?required-features = \["gui"\]/g)].map(
      (match) => match[1],
    );
    const bins = [...manifest.matchAll(/\[\[bin\]\]\s*name = "([^"]+)"/g)].map((match) => match[1]);
    for (const bin of bins.filter((name) => !gated.includes(name))) expect(cloud, bin).toContain(`--bin ${bin}`);
  });
});

describe("specification 004", () => {
  const tasks = raw("specs/004-remote-agents-and-session-posture/tasks.md");
  const research = read("specs/004-remote-agents-and-session-posture/research.md");
  const line = (id: string) => tasks.split("\n").find((l) => l.startsWith(`- [ ] [${id}]`) || l.startsWith(`- [x] [${id}]`)) ?? "";

  it("the tasks the integration landed are ticked and say they are on main", () => {
    for (const id of ["T-25", "T-26", "T-49", "T-52", "T-53", "T-56", "T-57"]) {
      expect(line(id), id).toMatch(/^- \[x\]/);
      expect(line(id), id).toMatch(/on `main` via 5fbfccf65/);
      expect(line(id), id).not.toMatch(/not on `main`|not merged|integrate\/remote-1129|cce033718|fix\/l\d|\(base:|lane `remote|remote\/p\d/);
    }
    expect(line("T-25")).toContain("waylode-ptyd");
    // T-55 is held by the owner; landing the integration does not deliver it.
    expect(line("T-55")).toMatch(/^- \[ \]/);
  });

  it("T-54 says a named pipe, not that the token never touches the host", () => {
    const t54 = line("T-54");
    expect(t54).toMatch(/not merged/);
    expect(t54).not.toMatch(/or a file on the host/);
    expect(t54).toMatch(/regular file on the host \(a 0600 named pipe/);
  });

  it("the Mac sign-in controls are a tracked task of their own", () => {
    expect(tasks).toMatch(/\[T-58\]/);
    expect(line("T-58")).toMatch(/T-54/);
  });

  it("the 11-28 research snapshot is superseded where it is wrong, not rewritten", () => {
    expect(research).toMatch(/only the desktop grants trust\.[^\n]*superseded by `\[T-49\]`/);
  });

  // The audited set (2026-11-30, every T-01..T-58 checked against main). Ticking another
  // task means adding it here with the evidence, so a tick cannot slip in unaudited.
  const onMain = [
    "T-01", "T-02", "T-03", "T-04", "T-05", "T-06", "T-21", "T-25", "T-26", "T-30", "T-36", "T-41",
    "T-49", "T-52", "T-53", "T-56", "T-57",
  ];

  it("exactly the audited tasks are ticked, each with a sha and no lane-branch wording", () => {
    const ticked = tasks.split("\n").flatMap((l) => l.match(/^- \[x\] \[(T-\d+)\]/)?.[1] ?? []);
    expect(ticked.sort()).toEqual([...onMain].sort());
    for (const id of onMain) {
      expect(line(id), id).toMatch(/^- \[x\] \[T-\d+\] \[US\d\] \(on `main` via [0-9a-f]{9}\b/);
      expect(line(id), id).not.toMatch(/\(blocked:/);
      expect(line(id), id).not.toMatch(/not on `main`|not merged|integrate\/remote-1129|cce033718|\(base:|lane `remote|remote\/p\d/);
    }
    // Held, owner-blocked or runner tasks stay open until each is re-audited against the landed
    // runner source: a tick needs the commit that put the task on main.
    for (const id of ["T-12", "T-14", "T-22", "T-27", "T-42", "T-54", "T-55", "T-58"]) expect(line(id), id).toMatch(/^- \[ \]/);
  });

  it("the index and spec.md say the runner source lands with the train, not that it is absent", () => {
    for (const file of ["src-tauri/src/runner/mod.rs", "src-tauri/src/commands/runners.rs"]) {
      expect(existsSync(path.join(root, file)), `${file} moved: update this test`).toBe(true);
    }
    const cell = raw("specs/README.md").split("\n").find((l) => l.startsWith("| [004 ")) ?? "";
    expect(cell).not.toMatch(/SSH runner[^|]*not on main/);
    expect(cell).toContain("`src-tauri/src/runner/`");
    const spec = raw("specs/004-remote-agents-and-session-posture/spec.md");
    const status = spec.split("\n").find((l) => l.startsWith("> **Status")) ?? "";
    expect(status).not.toMatch(/SSH runner \(`src-tauri\/src\/runner\/\*`\)[^.]*are not on `main`/);
    expect(status).toMatch(/SSH runner backend \(`src-tauri\/src\/runner\/\*`/);
  });

  it("spec.md and the index count what is on main instead of claiming 'Only' a few", () => {
    const spec = raw("specs/004-remote-agents-and-session-posture/spec.md");
    const status = spec.split("\n").find((l) => l.startsWith("> **Status")) ?? "";
    expect(status).not.toMatch(/Nothing here has shipped|\bOnly\b/);
    expect(status).toContain(`${onMain.length} of 58`);
    for (const id of onMain) expect(status, id).toContain(id);
    const cell = raw("specs/README.md").split("\n").find((l) => l.startsWith("| [004 ")) ?? "";
    expect(cell).toContain(`${onMain.length} of 58`);
  });

  it("spec.md records the owner's 2026-11-29 decisions", () => {
    const spec = read("specs/004-remote-agents-and-session-posture/spec.md");
    expect(spec).toMatch(/Decided - Trust tightening \(owner, 2026-11-29\)/);
    expect(spec).toMatch(/refuses under any agent marker/);
    expect(spec).toMatch(/Trust <parent folder>/);
  });
});

describe("user-facing coverage of the new trust behaviour", () => {
  it("CHANGELOG [Unreleased] names inert admission, trusted folders, revoke and the headless command", () => {
    const changelog = read("CHANGELOG.md");
    const unreleased = changelog.slice(changelog.indexOf("## [Unreleased]"), changelog.indexOf("## [0.2.0-beta.1]"));
    expect(unreleased).toMatch(/inert/i);
    expect(unreleased).toMatch(/trusted folder/i);
    expect(unreleased).toMatch(/always ask/i);
    expect(unreleased).toMatch(/waylode-mcp trust/);
  });

  it("getting-started, onboarding and troubleshooting explain a refusal and its remedy", () => {
    expect(read("docs/GETTING_STARTED.md")).toMatch(/Allowed automatically/);
    expect(read("docs/ONBOARDING.md")).toMatch(/Trusted folders/);
    const troubleshooting = read("wiki/Troubleshooting.md");
    expect(troubleshooting).toMatch(/REPOSITORY_TRUST_REQUIRED/);
    expect(troubleshooting).toMatch(/untrusted_repository/);
    expect(troubleshooting).toMatch(/REPOSITORY_DIRECTORY_IS_SHARED/);
  });

  it("the trust command's own help still exists for the docs to point at", () => {
    expect(existsSync(path.join(root, "src-tauri/src/trust_cli.rs")), "trust_cli.rs moved: update this test").toBe(true);
    expect(read("docs/AGENTS_GUIDE.md")).toMatch(/waylode-mcp trust --folder <dir>/);
  });
});

describe("public prose does not name lane branches", () => {
  /**
   * Files a person reads: every tracked page under docs/, plus the top-level pages. Only tracked
   * files ship, so a local page `.gitignore` keeps out (docs/design/) is not public prose.
   */
  const tracked = (dir: string): string[] =>
    execFileSync("git", ["ls-files", "-z", "--", dir], { cwd: root, encoding: "utf8" })
      .split("\0")
      .filter((file) => /\.(md|mdx|txt)$/.test(file));
  const PUBLIC_PROSE = [...tracked("docs"), "README.md", "CONTRIBUTING.md", "CHANGELOG.md"];
  /** A lane branch (`fix/l3-...`), or wording that places a claim at a lane's base instead of on main. */
  const LANE_WORDING = /fix\/l\d|lane's base|not on main/;

  it("scans a non-empty set of files", () => {
    expect(PUBLIC_PROSE.length).toBeGreaterThan(10);
  });

  it("names no lane branch and no 'lane's base' in docs/, README, CONTRIBUTING or CHANGELOG", () => {
    // A lane branch is deleted once it lands, so a page that waits on one is wrong the day it merges.
    const offenders = PUBLIC_PROSE.flatMap((file) =>
      raw(file)
        .split("\n")
        .flatMap((line, index) => (LANE_WORDING.test(line) ? [`${file}:${index + 1}: ${line.trim()}`] : [])),
    );
    expect(offenders).toEqual([]);
  });
});
