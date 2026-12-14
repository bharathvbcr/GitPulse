#!/usr/bin/env node
/**
 * Structured changelog, release-notes, and README channel generator.
 *
 * Reads `.changesets/config.json`, pending `.changesets/*.md` entries (and
 * optionally merged PR / conventional commits from `git log --from-git`),
 * produces Keep a Changelog sections compatible with `scripts/release-notes.mjs`
 * (`## [x.y.z-beta.n] - YYYY-MM-DD` / `## [x.y.z] - YYYY-MM-DD`), and keeps
 * `docs/RELEASE_NOTES_v<major>.<minor>.<patch>.md` and `README.md`'s current
 * channel section synchronized with `package.json` and `CHANGELOG.md`.
 *
 * Exit codes: 0 success / clean check · 1 validation or drift failure · 2 usage/internal error.
 */
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, readdirSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseReleaseVersion } from "./check-release-version.mjs";
import { extractNotes } from "./release-notes.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const VALID_BUMPS = Object.freeze(["major", "minor", "patch", "beta"]);
export const VALID_SECTIONS = Object.freeze([
  "Upgrade",
  "Added",
  "Changed",
  "Deprecated",
  "Removed",
  "Fixed",
  "Security",
]);

export const RELEASE_NOTES_HEADER_START = "<!-- release-notes:header:start -->";
export const RELEASE_NOTES_HEADER_END = "<!-- release-notes:header:end -->";
export const README_CHANNEL_START = "<!-- release-channel:start -->";
export const README_CHANNEL_END = "<!-- release-channel:end -->";
export const README_DOWNLOAD_START = "<!-- release-download:start -->";
export const README_DOWNLOAD_END = "<!-- release-download:end -->";

/**
 * @typedef {{
 *   repo: string,
 *   productName: string,
 *   changelogIntro: string,
 *   releaseNotesPattern: string,
 *   updateReadmeChannel: boolean,
 * }} ChangesetConfig
 *
 * @typedef {{
 *   file: string,
 *   bump: "major" | "minor" | "patch" | "beta",
 *   section: "Upgrade" | "Added" | "Changed" | "Deprecated" | "Removed" | "Fixed" | "Security",
 *   scope: string | null,
 *   pr: number | null,
 *   body: string,
 * }} ChangesetEntry
 */

/**
 * Load `.changesets/config.json` from `root`.
 *
 * @param {string} root
 * @returns {ChangesetConfig}
 */
export function loadConfig(root) {
  const configPath = path.join(root, ".changesets", "config.json");
  if (!existsSync(configPath)) {
    throw new Error(`missing ${path.relative(root, configPath)}`);
  }
  const raw = /** @type {Record<string, unknown>} */ (JSON.parse(readFileSync(configPath, "utf8")));
  if (typeof raw.repo !== "string" || !raw.repo.includes("/")) {
    throw new Error(`.changesets/config.json must set "repo" in "owner/name" format`);
  }
  if (typeof raw.productName !== "string" || !raw.productName.trim()) {
    throw new Error(`.changesets/config.json must set non-empty "productName"`);
  }
  if (typeof raw.changelogIntro !== "string" || !raw.changelogIntro.trim()) {
    throw new Error(`.changesets/config.json must set non-empty "changelogIntro"`);
  }
  const releaseNotesPattern =
    typeof raw.releaseNotesPattern === "string" && raw.releaseNotesPattern.trim()
      ? raw.releaseNotesPattern.trim()
      : "docs/RELEASE_NOTES_v{major}.{minor}.{patch}.md";
  return {
    repo: raw.repo.trim(),
    productName: raw.productName.trim(),
    changelogIntro: raw.changelogIntro.trim(),
    releaseNotesPattern,
    updateReadmeChannel: Boolean(raw.updateReadmeChannel),
  };
}

/**
 * Parse a single `.changesets/<slug>.md` file.
 *
 * @param {string} source
 * @param {string} fileLabel
 * @returns {ChangesetEntry}
 */
export function parseChangeset(source, fileLabel) {
  const normalized = source.replace(/\r\n/g, "\n");
  const match = /^---\n([\s\S]*?)\n---\n([\s\S]*)$/.exec(normalized);
  if (!match) {
    throw new Error(`${fileLabel}: missing YAML frontmatter delimited by ---`);
  }
  const [, frontmatter, rawBody] = match;
  /** @type {Record<string, string>} */
  const meta = {};
  for (const rawLine of frontmatter.split("\n")) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const colon = line.indexOf(":");
    if (colon === -1) throw new Error(`${fileLabel}: invalid frontmatter line ${JSON.stringify(line)}`);
    const key = line.slice(0, colon).trim();
    const val = line.slice(colon + 1).trim().replace(/^["']|["']$/g, "");
    meta[key] = val;
  }

  const bump = /** @type {ChangesetEntry["bump"]} */ (meta.bump);
  if (!VALID_BUMPS.includes(bump)) {
    throw new Error(`${fileLabel}: invalid bump ${JSON.stringify(meta.bump)} (expected ${VALID_BUMPS.join(", ")})`);
  }
  const section = /** @type {ChangesetEntry["section"]} */ (meta.section);
  if (!VALID_SECTIONS.includes(section)) {
    throw new Error(
      `${fileLabel}: invalid section ${JSON.stringify(meta.section)} (expected ${VALID_SECTIONS.join(", ")})`,
    );
  }
  let pr = null;
  if (meta.pr !== undefined && meta.pr !== "") {
    if (!/^[1-9]\d*$/.test(meta.pr)) {
      throw new Error(`${fileLabel}: pr must be a positive integer, got ${JSON.stringify(meta.pr)}`);
    }
    pr = Number(meta.pr);
  }
  const body = rawBody.trim();
  if (!body) {
    throw new Error(`${fileLabel}: changeset body must not be empty`);
  }
  return {
    file: fileLabel,
    bump,
    section,
    scope: meta.scope ? meta.scope.trim() : null,
    pr,
    body,
  };
}

/**
 * Discover and parse every pending `.changesets/*.md` file (excluding README.md).
 *
 * @param {string} root
 * @returns {ChangesetEntry[]}
 */
export function readChangesets(root) {
  const dir = path.join(root, ".changesets");
  if (!existsSync(dir)) return [];
  const files = readdirSync(dir)
    .filter((name) => name.endsWith(".md") && name.toLowerCase() !== "readme.md")
    .sort();
  return files.map((name) => {
    const full = path.join(dir, name);
    const rel = path.join(".changesets", name).split(path.sep).join("/");
    return parseChangeset(readFileSync(full, "utf8"), rel);
  });
}

/**
 * Compute the next lockstep version from `currentVersion` and a set of changeset entries.
 *
 * @param {string} currentVersion
 * @param {ChangesetEntry[]} entries
 * @returns {string}
 */
export function suggestNextVersion(currentVersion, entries) {
  const parsed = parseReleaseVersion(currentVersion);
  if (!parsed) throw new Error(`invalid current version: ${JSON.stringify(currentVersion)}`);
  if (entries.length === 0) return currentVersion;

  const rank = { beta: 0, patch: 1, minor: 2, major: 3 };
  let highest = "beta";
  for (const entry of entries) {
    if (rank[entry.bump] > rank[highest]) highest = entry.bump;
  }

  if (parsed.beta !== null) {
    if (highest === "beta" || highest === "patch") {
      return `${parsed.major}.${parsed.minor}.${parsed.patch}-beta.${parsed.beta + 1}`;
    }
    if (highest === "minor") {
      return `${parsed.major}.${parsed.minor + 1}.0-beta.1`;
    }
    return `${parsed.major + 1}.0.0-beta.1`;
  }

  if (highest === "major") return `${parsed.major + 1}.0.0`;
  if (highest === "minor") return `${parsed.major}.${parsed.minor + 1}.0`;
  if (highest === "patch") return `${parsed.major}.${parsed.minor}.${parsed.patch + 1}`;
  return `${parsed.major}.${parsed.minor}.${parsed.patch + 1}-beta.1`;
}

/**
 * Group structured entries into Keep a Changelog markdown sections (`### Added`, etc.).
 *
 * @param {ChangesetEntry[]} entries
 * @param {string} [repo]
 * @returns {string}
 */
export function renderChangesetSections(entries, repo) {
  /** @type {Map<string, string[]>} */
  const grouped = new Map();
  for (const section of VALID_SECTIONS) grouped.set(section, []);

  for (const entry of entries) {
    const list = grouped.get(entry.section);
    if (!list) continue;
    let text = entry.body;
    if (!text.startsWith("- ")) {
      const prefix = entry.scope ? `**${entry.scope}:** ` : "";
      text = `- ${prefix}${text}`;
    }
    if (entry.pr !== null && repo && !text.includes(`#${entry.pr}`)) {
      text = `${text} ([#${entry.pr}](https://github.com/${repo}/pull/${entry.pr}))`;
    }
    list.push(text);
  }

  /** @type {string[]} */
  const blocks = [];
  for (const section of VALID_SECTIONS) {
    const items = grouped.get(section) ?? [];
    if (items.length === 0) continue;
    blocks.push(`### ${section}\n\n${items.join("\n")}`);
  }
  return blocks.join("\n\n");
}

/**
 * Classify a git commit subject into a Keep a Changelog section + formatted bullet.
 *
 * @param {string} subject
 * @param {string} repo
 * @returns {ChangesetEntry | null}
 */
export function parseConventionalCommit(subject, repo) {
  const trimmed = subject.trim();
  if (!trimmed) return null;

  // Handle GitHub merge PR subjects: "Merge pull request #123 from branch: feat(x): ..."
  const mergeMatch = /^Merge pull request #(\d+) from [^:]+(?::\s*(.+))?$/.exec(trimmed);
  let pr = null;
  let effective = trimmed;
  if (mergeMatch) {
    pr = Number(mergeMatch[1]);
    if (!mergeMatch[2]) return null;
    effective = mergeMatch[2].trim();
  }

  const conv = /^([a-z]+)(?:\(([^)]+)\))?(!)?:\s+(.+)$/i.exec(effective);
  if (!conv) return null;
  const [, rawType, scope, breaking, summary] = conv;
  const type = rawType.toLowerCase();

  /** @type {ChangesetEntry["section"] | null} */
  let section = null;
  /** @type {ChangesetEntry["bump"]} */
  let bump = "patch";

  if (breaking) {
    section = "Upgrade";
    bump = "major";
  } else if (type === "feat") {
    section = "Added";
    bump = "minor";
  } else if (type === "fix") {
    section = "Fixed";
    bump = "patch";
  } else if (type === "sec" || type === "security") {
    section = "Security";
    bump = "patch";
  } else if (type === "perf" || type === "refactor" || type === "ci" || type === "docs" || type === "build") {
    section = "Changed";
    bump = "patch";
  } else {
    return null;
  }

  const prSuffix = pr !== null ? ` ([#${pr}](https://github.com/${repo}/pull/${pr}))` : "";
  const scopePrefix = scope ? `**${scope}:** ` : "";
  return {
    file: "git-log",
    bump,
    section,
    scope: scope ?? null,
    pr,
    body: `- ${scopePrefix}${summary}${prSuffix}`,
  };
}

/**
 * Collect structured entries from `git log` in `root` (since `sinceRef` if provided).
 *
 * @param {string} root
 * @param {string} repo
 * @param {{ since?: string, maxCount?: number }} [options]
 * @returns {ChangesetEntry[]}
 */
export function collectGitEntries(root, repo, options = {}) {
  const range = options.since ? `${options.since}..HEAD` : "HEAD";
  const maxCount = options.maxCount ?? 50;
  const raw = execFileSync(
    "git",
    ["log", `--max-count=${maxCount}`, "--format=%s", range],
    { cwd: root, encoding: "utf8" },
  );
  /** @type {ChangesetEntry[]} */
  const entries = [];
  const seen = new Set();
  for (const line of raw.split(/\r?\n/)) {
    const parsed = parseConventionalCommit(line, repo);
    if (!parsed) continue;
    const key = parsed.body.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    entries.push(parsed);
  }
  return entries;
}

/**
 * Ensure `CHANGELOG.md` uses the configured product branding intro line.
 *
 * @param {string} markdown
 * @param {ChangesetConfig} config
 * @returns {string}
 */
export function normalizeChangelogIntro(markdown, config) {
  const eol = markdown.includes("\r\n") ? "\r\n" : "\n";
  const lines = markdown.replace(/\r\n/g, "\n").split("\n");
  for (let i = 0; i < Math.min(lines.length, 10); i += 1) {
    if (/^All notable changes to .+ are documented here\.\s*$/.test(lines[i])) {
      lines[i] = config.changelogIntro;
      break;
    }
  }
  return lines.join(eol);
}

/**
 * Resolve the release notes doc path for `version` using `config.releaseNotesPattern`.
 *
 * @param {string} root
 * @param {ChangesetConfig} config
 * @param {string} version
 * @returns {{ abs: string, rel: string }}
 */
export function resolveReleaseNotesPath(root, config, version) {
  const parsed = parseReleaseVersion(version);
  if (!parsed) throw new Error(`invalid release version: ${JSON.stringify(version)}`);
  const rel = config.releaseNotesPattern
    .replace(/\{major\}/g, String(parsed.major))
    .replace(/\{minor\}/g, String(parsed.minor))
    .replace(/\{patch\}/g, String(parsed.patch))
    .replace(/\{version\}/g, version);
  return { abs: path.join(root, rel), rel };
}

/**
 * Render the generated header block for `docs/RELEASE_NOTES_v<major>.<minor>.<patch>.md`.
 *
 * @param {{ config: ChangesetConfig, version: string, date: string }} input
 * @returns {string}
 */
export function renderReleaseNotesHeader({ config, version, date }) {
  const parsed = parseReleaseVersion(version);
  if (!parsed) throw new Error(`invalid release version: ${JSON.stringify(version)}`);
  const baseVersion = `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  const isBeta = parsed.beta !== null;
  const tag = `v${version}`;
  const heading = isBeta
    ? `# ${config.productName} ${baseVersion} (beta ${parsed.beta})`
    : `# ${config.productName} ${baseVersion}`;
  const releaseUrl = `https://github.com/${config.repo}/releases/tag/${tag}`;
  const channelText = isBeta ? `beta pre-release (\`${tag}\`)` : `stable release (\`${tag}\`)`;
  const binarySummary =
    "`Waylode.app`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`, and `wayloded`";

  const scopeSentence = config.updateReadmeChannel
    ? `All 14 non-fuzz monorepo manifests ship in lockstep at \`${version}\`.`
    : `Published independently from \`${config.repo}\` at \`${version}\`.`;

  return [
    RELEASE_NOTES_HEADER_START,
    heading,
    "",
    `> **Release:** [\`${tag}\`](${releaseUrl}) · **Channel:** ${isBeta ? "Beta" : "Stable"} · **Date:** ${date} · **Binaries:** ${binarySummary}`,
    "",
    `${config.productName} ${baseVersion} is currently published as ${channelText} on ${date}. ${scopeSentence} See the [CHANGELOG](../CHANGELOG.md) for the complete section extracted by \`bun run release:notes -- --tag ${tag}\` and [Install](INSTALLATION.md) for platform installers.`,
    RELEASE_NOTES_HEADER_END,
  ].join("\n");
}

/**
 * Replace a marker-delimited block in `source`, preserving surrounding content and EOL style.
 *
 * @param {string} source
 * @param {string} startMarker
 * @param {string} endMarker
 * @param {string} replacement
 * @returns {{ updated: string, found: boolean }}
 */
export function replaceMarkerBlock(source, startMarker, endMarker, replacement) {
  const eol = source.includes("\r\n") ? "\r\n" : "\n";
  const normalized = source.replace(/\r\n/g, "\n");
  const startIdx = normalized.indexOf(startMarker);
  const endIdx = normalized.indexOf(endMarker);
  if (startIdx === -1 || endIdx === -1 || endIdx < startIdx) {
    return { updated: source, found: false };
  }
  const before = normalized.slice(0, startIdx);
  const after = normalized.slice(endIdx + endMarker.length);
  const next = `${before}${replacement.replace(/\r\n/g, "\n")}${after}`;
  return { updated: next.replace(/\n/g, eol), found: true };
}

/**
 * Render or update `docs/RELEASE_NOTES_v<major>.<minor>.<patch>.md` from active release metadata.
 *
 * @param {{ existing: string | null, config: ChangesetConfig, version: string, date: string, changelogBody: string }} input
 * @returns {string}
 */
export function renderReleaseNotesDoc({ existing, config, version, date, changelogBody }) {
  const header = renderReleaseNotesHeader({ config, version, date });
  if (existing === null) {
    return `${header}\n\n## Release Notes\n\n${changelogBody.trim()}\n`;
  }
  const replaced = replaceMarkerBlock(existing, RELEASE_NOTES_HEADER_START, RELEASE_NOTES_HEADER_END, header);
  if (!replaced.found) {
    throw new Error(
      `release notes document is missing ${RELEASE_NOTES_HEADER_START} ... ${RELEASE_NOTES_HEADER_END} markers`,
    );
  }
  return replaced.updated;
}

/**
 * Render the generated current-channel block for `README.md`.
 *
 * @param {{ config: ChangesetConfig, version: string, date: string }} input
 * @returns {string}
 */
export function renderReadmeChannelBlock({ config, version, date }) {
  const parsed = parseReleaseVersion(version);
  if (!parsed) throw new Error(`invalid release version: ${JSON.stringify(version)}`);
  const baseVersion = `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  const isBeta = parsed.beta !== null;
  const tag = `v${version}`;
  const releaseUrl = `https://github.com/${config.repo}/releases/tag/${tag}`;
  const heading = isBeta
    ? `## ${config.productName} ${baseVersion} (beta ${parsed.beta}) and \`main\``
    : `## ${config.productName} ${baseVersion} and \`main\``;
  const releaseNotesRel = resolveReleaseNotesPath(".", config, version).rel;
  const summary = isBeta
    ? `${config.productName} ${baseVersion} is out in beta as [\`${tag}\`](${releaseUrl}) (${date}), a GitHub pre-release for macOS, Windows and Linux; the stable ${baseVersion} release follows. Packaged builds ship under the Waylode names (\`Waylode.app\`, \`waylode-mcp\`, \`waylode-hook\`, \`waylode-ptyd\`, \`wayloded\`) in lockstep at \`${version}\` (the earlier \`v0.2.0-beta.1\` pre-rename build was macOS-only).`
    : `${config.productName} ${baseVersion} is out as [\`${tag}\`](${releaseUrl}) (${date}) for macOS, Windows and Linux. Packaged builds ship under the Waylode names (\`Waylode.app\`, \`waylode-mcp\`, \`waylode-hook\`, \`waylode-ptyd\`, \`wayloded\`) in lockstep at \`${version}\`.`;

  return [
    README_CHANNEL_START,
    heading,
    "",
    `${summary} See the [${baseVersion} release notes](${releaseNotesRel}) and [versioning](docs/INSTALLATION.md#versions-and-channels).`,
    README_CHANNEL_END,
  ].join("\n");
}

/**
 * Render the inline top download link for `README.md`.
 *
 * @param {{ config: ChangesetConfig, version: string }} input
 * @returns {string}
 */
export function renderReadmeDownloadLink({ config, version }) {
  const parsed = parseReleaseVersion(version);
  if (!parsed) throw new Error(`invalid release version: ${JSON.stringify(version)}`);
  const baseVersion = `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  const isBeta = parsed.beta !== null;
  const tag = `v${version}`;
  const label = isBeta ? `Download the ${baseVersion} beta (${tag})` : `Download ${config.productName} ${baseVersion}`;
  return `${README_DOWNLOAD_START}[${label}](https://github.com/${config.repo}/releases/tag/${tag})${README_DOWNLOAD_END}`;
}

/**
 * Update `README.md` channel and download markers from active release metadata.
 *
 * @param {{ readme: string, config: ChangesetConfig, version: string, date: string }} input
 * @returns {string}
 */
export function renderReadme({ readme, config, version, date }) {
  const channelBlock = renderReadmeChannelBlock({ config, version, date });
  const withChannel = replaceMarkerBlock(readme, README_CHANNEL_START, README_CHANNEL_END, channelBlock);
  if (!withChannel.found) {
    throw new Error(`README.md is missing ${README_CHANNEL_START} ... ${README_CHANNEL_END} markers`);
  }
  const downloadBlock = renderReadmeDownloadLink({ config, version });
  const withDownload = replaceMarkerBlock(
    withChannel.updated,
    README_DOWNLOAD_START,
    README_DOWNLOAD_END,
    downloadBlock,
  );
  return withDownload.found ? withDownload.updated : withChannel.updated;
}

/**
 * Insert or promote a version section in `CHANGELOG.md`, combining any pending
 * `.changesets/*.md` entries with existing `## [Unreleased]` content.
 *
 * @param {{ markdown: string, config: ChangesetConfig, version: string, date: string, entries: ChangesetEntry[] }} input
 * @returns {string}
 */
export function buildPromotedChangelog({ markdown, config, version, date, entries }) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) {
    throw new Error(`--date must be YYYY-MM-DD, got ${JSON.stringify(date)}`);
  }
  const existing = extractNotes(markdown, version);
  if (existing.found) {
    throw new Error(`CHANGELOG.md already has a section for [${version}]`);
  }
  const branded = normalizeChangelogIntro(markdown, config);
  const eol = branded.includes("\r\n") ? "\r\n" : "\n";
  const lines = branded.replace(/\r\n/g, "\n").split("\n");
  const unreleasedIndex = lines.findIndex((line) => /^##\s+\[Unreleased\]\s*$/.test(line));
  if (unreleasedIndex === -1) {
    throw new Error("CHANGELOG.md has no ## [Unreleased] heading");
  }
  const FOOTER_LINK_RE = /^\[[^\]]+\]:\s+https?:\/\//;
  let nextHeading = lines.length;
  for (let i = unreleasedIndex + 1; i < lines.length; i += 1) {
    if (/^##\s+\[/.test(lines[i]) || FOOTER_LINK_RE.test(lines[i])) {
      nextHeading = i;
      break;
    }
  }
  const existingUnreleased = lines.slice(unreleasedIndex + 1, nextHeading).join("\n").trim();
  const renderedEntries = renderChangesetSections(entries, config.repo).trim();
  const body = [renderedEntries, existingUnreleased].filter(Boolean).join("\n\n").trim();
  if (!body) {
    throw new Error("no pending .changesets/*.md entries and ## [Unreleased] is empty; nothing to promote");
  }

  const rest = [...lines.slice(nextHeading)];
  const versionLinkPrefix = `[${version}]:`;
  const hasVersionLink = rest.some((line) => line.startsWith(versionLinkPrefix));
  const unreleasedLinkIdx = rest.findIndex((line) =>
    /^\[Unreleased\]:\s+(https?:\/\/\S+?)\/compare\/(v[^\s.]+(?:\.[^\s.]+)*)\.\.\.HEAD\s*$/i.test(line),
  );
  if (unreleasedLinkIdx !== -1) {
    const match = /^(\[Unreleased\]:\s+)(https?:\/\/\S+?)\/compare\/(v[^\s.]+(?:\.[^\s.]+)*)\.\.\.HEAD\s*$/i.exec(
      rest[unreleasedLinkIdx],
    );
    if (match) {
      const [, prefix, repoBase, prevTag] = match;
      const nextTag = `v${version}`;
      rest[unreleasedLinkIdx] = `${prefix}${repoBase}/compare/${nextTag}...HEAD`;
      if (!hasVersionLink) {
        rest.splice(unreleasedLinkIdx + 1, 0, `[${version}]: ${repoBase}/compare/${prevTag}...${nextTag}`);
      }
    }
  }

  return [
    ...lines.slice(0, unreleasedIndex + 1),
    "",
    `## [${version}] - ${date}`,
    "",
    body,
    "",
    ...rest,
  ].join(eol);
}

/**
 * Atomic file write helper.
 *
 * @param {string} filePath
 * @param {string} content
 */
function writeAtomic(filePath, content) {
  mkdirSync(path.dirname(filePath), { recursive: true });
  const tmp = `${filePath}.tmp.${process.pid}.${Date.now()}`;
  try {
    writeFileSync(tmp, content, "utf8");
    renameSync(tmp, filePath);
  } catch (err) {
    try {
      unlinkSync(tmp);
    } catch {
      // ignore
    }
    throw err;
  }
}

/**
 * Synchronize or validate `CHANGELOG.md`, `docs/RELEASE_NOTES_v*.md`, and `README.md`
 * against the active version in `package.json` (or an explicit `version` / `date`).
 *
 * @param {{
 *   root: string,
 *   version?: string,
 *   date?: string,
 *   check?: boolean,
 *   dryRun?: boolean,
 *   promote?: boolean,
 *   consume?: boolean,
 *   fromGit?: boolean,
 *   since?: string,
 * }} options
 */
export function runChangelogSync(options) {
  const { root, check = false, dryRun = false, promote = false, consume = false, fromGit = false, since } = options;
  const config = loadConfig(root);
  const pkgPath = path.join(root, "package.json");
  const pkg = /** @type {{ version?: unknown }} */ (JSON.parse(readFileSync(pkgPath, "utf8")));
  const activeVersion = options.version ?? (typeof pkg.version === "string" ? pkg.version : "");
  if (!parseReleaseVersion(activeVersion)) {
    throw new Error(`invalid active version: ${JSON.stringify(activeVersion)}`);
  }

  const changesets = readChangesets(root);
  const gitEntries = fromGit ? collectGitEntries(root, config.repo, { since }) : [];
  const allEntries = [...changesets, ...gitEntries];
  const suggestedNext = suggestNextVersion(activeVersion, allEntries);

  const changelogPath = path.join(root, "CHANGELOG.md");
  const beforeChangelog = readFileSync(changelogPath, "utf8");
  let afterChangelog = normalizeChangelogIntro(beforeChangelog, config);

  const today = new Date().toISOString().slice(0, 10);
  if (promote) {
    const promoteDate = options.date ?? today;
    afterChangelog = buildPromotedChangelog({
      markdown: afterChangelog,
      config,
      version: activeVersion,
      date: promoteDate,
      entries: allEntries,
    });
  }

  const notes = extractNotes(afterChangelog, activeVersion);
  /** @type {string[]} */
  const violations = [];
  if (!notes.found) {
    violations.push(`CHANGELOG.md has no non-empty section for [${activeVersion}]`);
  }
  const releaseDate = options.date ?? (notes.found && notes.date ? notes.date : today);
  if (notes.found && !notes.date) {
    violations.push(`CHANGELOG.md section [${activeVersion}] is missing a YYYY-MM-DD release date`);
  }

  const { abs: releaseNotesAbs, rel: releaseNotesRel } = resolveReleaseNotesPath(root, config, activeVersion);
  const existingReleaseNotes = existsSync(releaseNotesAbs) ? readFileSync(releaseNotesAbs, "utf8") : null;
  const afterReleaseNotes = renderReleaseNotesDoc({
    existing: existingReleaseNotes,
    config,
    version: activeVersion,
    date: releaseDate,
    changelogBody: notes.found ? notes.body : renderChangesetSections(allEntries, config.repo),
  });

  const readmePath = path.join(root, "README.md");
  const beforeReadme = config.updateReadmeChannel && existsSync(readmePath) ? readFileSync(readmePath, "utf8") : null;
  const afterReadme =
    beforeReadme !== null
      ? renderReadme({ readme: beforeReadme, config, version: activeVersion, date: releaseDate })
      : null;

  /** @type {Array<{ file: string, rel: string, before: string | null, after: string }>} */
  const planned = [
    { file: changelogPath, rel: "CHANGELOG.md", before: beforeChangelog, after: afterChangelog },
    { file: releaseNotesAbs, rel: releaseNotesRel, before: existingReleaseNotes, after: afterReleaseNotes },
  ];
  if (afterReadme !== null) {
    planned.push({ file: readmePath, rel: "README.md", before: beforeReadme, after: afterReadme });
  }

  const changed = planned.filter((item) => item.before !== item.after);
  if (check) {
    for (const item of changed) {
      violations.push(`${item.rel} is out of sync with active release metadata (${activeVersion} / ${releaseDate})`);
    }
  } else if (!dryRun) {
    for (const item of changed) {
      writeAtomic(item.file, item.after);
    }
    if (promote && consume) {
      for (const entry of changesets) {
        const full = path.join(root, entry.file);
        if (existsSync(full)) unlinkSync(full);
      }
    }
  }

  return {
    ok: violations.length === 0,
    repo: config.repo,
    productName: config.productName,
    version: activeVersion,
    date: releaseDate,
    suggestedNext,
    changesets: changesets.map((c) => c.file),
    gitEntriesCount: gitEntries.length,
    updated: changed.map((c) => c.rel),
    violations,
    check,
    dryRun,
  };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  let root = REPO_ROOT;
  /** @type {string | undefined} */
  let version;
  /** @type {string | undefined} */
  let date;
  /** @type {string | undefined} */
  let since;
  let check = false;
  let dryRun = false;
  let promote = false;
  let consume = false;
  let fromGit = false;
  let json = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = (/** @type {string} */ flag) => {
      const val = argv[++i];
      if (val === undefined) throw new Error(`${flag} requires a value`);
      return val;
    };
    if (arg === "--check") check = true;
    else if (arg === "--dry-run") dryRun = true;
    else if (arg === "--promote") promote = true;
    else if (arg === "--consume") consume = true;
    else if (arg === "--from-git") fromGit = true;
    else if (arg === "--sync-docs") {
      // default sync mode (kept explicit for clarity in npm scripts)
    } else if (arg === "--json") json = true;
    else if (arg === "--root") root = path.resolve(next(arg));
    else if (arg === "--version") version = next(arg).replace(/^v/, "");
    else if (arg === "--date") date = next(arg);
    else if (arg === "--since") since = next(arg);
    else throw new Error(`unknown argument: ${arg}`);
  }
  return { root, version, date, since, check, dryRun, promote, consume, fromGit, json };
}

export function usage() {
  return formatUsage({
    name: "generate-changelog",
    summary: "Generate and verify CHANGELOG.md, docs/RELEASE_NOTES_v*.md, and README.md channel metadata from .changesets/ or git history.",
    flags: [
      { flag: "--check", description: "verify CHANGELOG.md, release notes, and README channel markers match package.json" },
      { flag: "--sync-docs", description: "update release notes and README channel markers to match package.json and CHANGELOG.md" },
      { flag: "--promote", description: "promote pending .changesets/*.md and ## [Unreleased] into ## [<version>] - <date>" },
      { flag: "--consume", description: "delete consumed .changesets/*.md files after --promote" },
      { flag: "--from-git", description: "include conventional commits / merged PRs from git log" },
      { flag: "--since <ref>", description: "git ref range start for --from-git (e.g. v0.2.0-beta.2)" },
      { flag: "--version <ver>", description: "override target version (default: package.json version)" },
      { flag: "--date <YYYY-MM-DD>", description: "override release date" },
      { flag: "--root <dir>", description: "repository root directory" },
      { flag: "--dry-run", description: "report planned edits without writing files" },
      { flag: "--json", description: "print machine-readable JSON output" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 success / clean · 1 drift or validation failure · 2 bad arguments or internal error",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    console.error(`generate-changelog: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  let result;
  try {
    result = runChangelogSync(opts);
  } catch (err) {
    console.error(`generate-changelog: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
  if (opts.json) {
    console.log(JSON.stringify(result, null, 2));
  } else if (result.ok) {
    const verb = result.check ? "Verified" : result.dryRun ? "Dry run" : "Synchronized";
    console.log(
      `${verb} release metadata for ${result.productName} ${result.version} (${result.date})` +
        (result.updated.length > 0 ? ` — ${result.updated.join(", ")}` : " — all files up to date."),
    );
  } else {
    console.error(`FAIL: release metadata out of sync for ${result.productName} ${result.version}:`);
    for (const v of result.violations) console.error(`  - ${v}`);
  }
  return result.ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
