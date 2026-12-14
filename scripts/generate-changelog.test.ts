import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import {
  README_CHANNEL_END,
  README_CHANNEL_START,
  README_DOWNLOAD_END,
  README_DOWNLOAD_START,
  RELEASE_NOTES_HEADER_END,
  RELEASE_NOTES_HEADER_START,
  parseChangeset,
  parseConventionalCommit,
  renderChangesetSections,
  renderReadme,
  renderReleaseNotesDoc,
  runChangelogSync,
  suggestNextVersion,
} from "./generate-changelog.mjs";
import { extractNotes } from "./release-notes.mjs";

const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

describe("generate-changelog", () => {
  it("parses valid changeset frontmatter and rejects malformed entries", () => {
    const entry = parseChangeset(
      [
        "---",
        "bump: minor",
        "section: Added",
        "scope: mobile",
        "pr: 108",
        "---",
        "",
        "- **Explicit Expo OTA runtime.** Decoupled runtimeVersion from package.json.",
      ].join("\n"),
      ".changesets/mobile-ota.md",
    );
    expect(entry).toEqual({
      file: ".changesets/mobile-ota.md",
      bump: "minor",
      section: "Added",
      scope: "mobile",
      pr: 108,
      body: "- **Explicit Expo OTA runtime.** Decoupled runtimeVersion from package.json.",
    });

    expect(() => parseChangeset("no frontmatter", "bad.md")).toThrow(/missing YAML frontmatter/);
    expect(() =>
      parseChangeset("---\nbump: bogus\nsection: Added\n---\nbody\n", "bad.md"),
    ).toThrow(/invalid bump/);
    expect(() =>
      parseChangeset("---\nbump: patch\nsection: Unknown\n---\nbody\n", "bad.md"),
    ).toThrow(/invalid section/);
    expect(() =>
      parseChangeset("---\nbump: patch\nsection: Fixed\n---\n\n", "bad.md"),
    ).toThrow(/must not be empty/);
  });

  it("computes the next lockstep version from pending changeset bumps", () => {
    const mk = (bump: "major" | "minor" | "patch" | "beta") => ({
      file: "x.md",
      bump,
      section: "Changed" as const,
      scope: null,
      pr: null,
      body: "- x",
    });
    expect(suggestNextVersion("0.2.0-beta.2", [mk("beta")])).toBe("0.2.0-beta.3");
    expect(suggestNextVersion("0.2.0-beta.2", [mk("patch")])).toBe("0.2.0-beta.3");
    expect(suggestNextVersion("0.2.0-beta.2", [mk("minor")])).toBe("0.3.0-beta.1");
    expect(suggestNextVersion("0.2.0-beta.2", [mk("major")])).toBe("1.0.0-beta.1");
    expect(suggestNextVersion("0.2.0", [mk("patch")])).toBe("0.2.1");
    expect(suggestNextVersion("0.2.0", [mk("minor")])).toBe("0.3.0");
    expect(suggestNextVersion("0.2.0", [mk("beta")])).toBe("0.2.1-beta.1");
  });

  it("classifies conventional commits and PR merge subjects", () => {
    expect(
      parseConventionalCommit(
        "Merge pull request #226 from branch: fix(terminal): track per-session paste state",
        "bharathvbcr/GitPulse-labs",
      ),
    ).toMatchObject({
      section: "Fixed",
      scope: "terminal",
      pr: 226,
      body: "- **terminal:** track per-session paste state ([#226](https://github.com/bharathvbcr/GitPulse-labs/pull/226))",
    });
    expect(parseConventionalCommit("feat(team): four-domain rekey", "bharathvbcr/GitPulse-labs")).toMatchObject({
      section: "Added",
      scope: "team",
      pr: null,
    });
    expect(parseConventionalCommit("test(team): helper cleanup", "bharathvbcr/GitPulse-labs")).toBeNull();
  });

  it("groups entries in canonical Keep a Changelog order", () => {
    const rendered = renderChangesetSections(
      [
        { file: "a.md", bump: "patch", section: "Fixed", scope: "cli", pr: 12, body: "fix crash" },
        { file: "b.md", bump: "minor", section: "Added", scope: null, pr: null, body: "- **New feature.** Works." },
      ],
      "bharathvbcr/GitPulse",
    );
    expect(rendered).toContain("### Added\n\n- **New feature.** Works.\n\n### Fixed\n\n- **cli:** fix crash ([#12](https://github.com/bharathvbcr/GitPulse/pull/12))");
  });

  it("promotes changesets, updates RELEASE_NOTES and README channel markers, and passes release-notes extraction", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "waylode-changelog-"));
    tempDirs.push(dir);
    await mkdir(path.join(dir, ".changesets"), { recursive: true });
    await mkdir(path.join(dir, "docs"), { recursive: true });

    await writeFile(
      path.join(dir, ".changesets", "config.json"),
      JSON.stringify(
        {
          repo: "bharathvbcr/GitPulse",
          productName: "Waylode",
          changelogIntro: "All notable changes to Waylode are documented here.",
          releaseNotesPattern: "docs/RELEASE_NOTES_v{major}.{minor}.{patch}.md",
          updateReadmeChannel: true,
        },
        null,
        2,
      ),
    );
    await writeFile(
      path.join(dir, ".changesets", "lockstep-versioning.md"),
      [
        "---",
        "bump: beta",
        "section: Changed",
        "scope: release",
        "pr: 110",
        "---",
        "",
        "- **Lockstep versioning.** All 14 manifests now share one version.",
      ].join("\n"),
    );
    await writeFile(path.join(dir, "package.json"), JSON.stringify({ name: "waylode", version: "0.2.0-beta.3" }, null, 2));
    await writeFile(
      path.join(dir, "CHANGELOG.md"),
      [
        "# Changelog",
        "",
        "All notable changes to GitPulse are documented here.",
        "",
        "## [Unreleased]",
        "",
        "## [0.2.0-beta.2] - 2026-12-06",
        "",
        "### Added",
        "",
        "- Prior beta",
        "",
        "[Unreleased]: https://github.com/bharathvbcr/GitPulse/compare/v0.2.0-beta.2...HEAD",
        "[0.2.0-beta.2]: https://github.com/bharathvbcr/GitPulse/compare/v0.2.0-beta.1...v0.2.0-beta.2",
        "",
      ].join("\n"),
    );
    await writeFile(
      path.join(dir, "docs", "RELEASE_NOTES_v0.2.0.md"),
      `${RELEASE_NOTES_HEADER_START}\n# Old\n${RELEASE_NOTES_HEADER_END}\n\n## Highlights\n\n- Kept\n`,
    );
    await writeFile(
      path.join(dir, "README.md"),
      `${README_DOWNLOAD_START}[old](x)${README_DOWNLOAD_END}\n\n${README_CHANNEL_START}\n## Old\n${README_CHANNEL_END}\n`,
    );

    const promoted = runChangelogSync({
      root: dir,
      promote: true,
      consume: true,
      date: "2026-12-14",
    });
    expect(promoted.ok).toBe(true);
    expect(promoted.updated).toEqual(["CHANGELOG.md", "docs/RELEASE_NOTES_v0.2.0.md", "README.md"]);

    const changelog = await readFile(path.join(dir, "CHANGELOG.md"), "utf8");
    expect(changelog).toContain("All notable changes to Waylode are documented here.");
    expect(changelog).toContain("## [0.2.0-beta.3] - 2026-12-14");
    expect(changelog).toContain("[Unreleased]: https://github.com/bharathvbcr/GitPulse/compare/v0.2.0-beta.3...HEAD");
    expect(changelog).toContain("[0.2.0-beta.3]: https://github.com/bharathvbcr/GitPulse/compare/v0.2.0-beta.2...v0.2.0-beta.3");

    const extracted = extractNotes(changelog, "v0.2.0-beta.3");
    expect(extracted.found).toBe(true);
    if (extracted.found) {
      expect(extracted.date).toBe("2026-12-14");
      expect(extracted.body).toContain("Lockstep versioning.");
    }

    const releaseNotes = await readFile(path.join(dir, "docs", "RELEASE_NOTES_v0.2.0.md"), "utf8");
    expect(releaseNotes).toContain("# Waylode 0.2.0 (beta 3)");
    expect(releaseNotes).toContain("2026-12-14");
    expect(releaseNotes).toContain("## Highlights");

    const readme = await readFile(path.join(dir, "README.md"), "utf8");
    expect(readme).toContain("## Waylode 0.2.0 (beta 3) and `main`");
    expect(readme).toContain("v0.2.0-beta.3");
    expect(readme).toContain("Waylode.app");

    const checked = runChangelogSync({ root: dir, check: true });
    expect(checked.ok).toBe(true);
    expect(checked.violations).toEqual([]);
  });

  it("detects stale RELEASE_NOTES and README markers under --check", () => {
    const config = {
      repo: "bharathvbcr/GitPulse",
      productName: "Waylode",
      changelogIntro: "All notable changes to Waylode are documented here.",
      releaseNotesPattern: "docs/RELEASE_NOTES_v{major}.{minor}.{patch}.md",
      updateReadmeChannel: true,
    };
    const nextNotes = renderReleaseNotesDoc({
      existing: null,
      config,
      version: "0.3.0",
      date: "2026-12-20",
      changelogBody: "### Added\n\n- Stable release",
    });
    expect(nextNotes).toContain("# Waylode 0.3.0");
    expect(nextNotes).toContain("Stable");

    const nextReadme = renderReadme({
      readme: `${README_CHANNEL_START}\nstale\n${README_CHANNEL_END}\n`,
      config,
      version: "0.3.0",
      date: "2026-12-20",
    });
    expect(nextReadme).toContain("## Waylode 0.3.0 and `main`");
    expect(nextReadme).toContain("2026-12-20");
  });
});
