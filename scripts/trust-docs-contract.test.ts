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
 * Every assertion here failed against the text before the 2026-11-29 trust
 * lane; each one names the claim it keeps true.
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
  "scripts/cloud/session-start.sh",
  "scripts/cloud/setup.sh",
];

describe("who can grant trust", () => {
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

  it("AGENTS.md and CLAUDE.md are the same file and name every way in", () => {
    const agents = read("AGENTS.md");
    expect(read("CLAUDE.md")).toBe(agents);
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

  it("the headless build command is the one `bun run check:headless` compiles, or names the same binaries", () => {
    // The document lists the four binaries that do not require the `gui` feature.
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
  const line = (id: string) => tasks.split("\n").find((l) => l.includes(`[${id}]`)) ?? "";

  it("T-25 to T-57 that are in the integrated tree are not described as unmerged", () => {
    for (const id of ["T-25", "T-26", "T-49", "T-52", "T-53", "T-56", "T-57"]) {
      expect(line(id), id).toMatch(/^- \[x\]/);
      expect(line(id), id).not.toMatch(/not merged/);
      expect(line(id), id).toMatch(/integrate\/remote-1129/);
    }
    expect(line("T-25")).toContain("waylode-ptyd");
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
    // Skipped when the trust CLI is absent from the tree (an older base): there is nothing to document.
    if (!existsSync(path.join(root, "src-tauri/src/trust_cli.rs"))) return;
    expect(read("docs/AGENTS_GUIDE.md")).toMatch(/waylode-mcp trust --folder <dir>/);
  });
});
