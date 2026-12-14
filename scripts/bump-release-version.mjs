#!/usr/bin/env node
/**
 * Bump the Waylode release version across every discovered manifest and lockfile
 * in one atomic pass, reusing `scripts/check-release-version.mjs` for discovery
 * and validation so the bump list can never drift from the release gate.
 *
 * Updates:
 *   - package.json (`version`)
 *   - src-tauri/tauri.conf.json (`version`, `bundle.windows.wix.version`, `bundle.targets`)
 *   - src-tauri/Cargo.toml (`[package].version`)
 *   - src-tauri/Cargo.lock (`waylode` entry)
 *   - crates/<name>/Cargo.toml & Cargo.lock for companion crates that depend on `waylode`, plus APP_VERSIONED_CRATES
 *   - every discovered plugin manifest under `plugins/<name>/`
 *   - any root marketplace manifest carrying a `version` field
 *   - optionally `CHANGELOG.md` (`--promote-changelog`)
 *
 * Exit codes: 0 bumped (or dry-run valid) · 1 invalid version or post-check failed · 2 usage/internal error.
 */
import { existsSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  BETA_BUNDLE_TARGETS,
  CRATE_NAME,
  IOS_NSE_INFO_PLIST_PATH,
  MARKETPLACE_MANIFESTS,
  MOBILE_APP_CONFIG_PATH,
  OPTIONAL_PLUGIN_MANIFESTS,
  REQUIRED_PLUGIN_MANIFEST,
  crateFollowsAppVersion,
  defaultSources,
  discoverCrateLocks,
  discoverInternalCrateManifests,
  discoverPluginPackages,
  discoverWorkspacePackageManifests,
  iosShortVersion,
  msiVersion,
  parseCargoLockVersion,
  parseCargoTomlName,
  parseReleaseVersion,
  runVersionCheck,
} from "./check-release-version.mjs";
import { extractNotes } from "./release-notes.mjs";
import {
  README_CHANNEL_START,
  RELEASE_NOTES_HEADER_START,
  buildPromotedChangelog,
  loadConfig,
  readChangesets,
  renderReadme,
  renderReleaseNotesDoc,
  resolveReleaseNotesPath,
} from "./generate-changelog.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const MSI_MAJOR_MINOR_MAX = 255;
const MSI_FIELD_MAX = 65535;
const DOC_LINK_FILES = ["README.md", "docs/README.md", "docs/INSTALLATION.md", "wiki/Installation.md"];

/**
 * Normalize and validate a target version (accepting `X.Y.Z`, `X.Y.Z-beta.N`,
 * or either with a leading `v`), including MSI numeric bounds.
 *
 * @param {string} raw
 * @returns {{ ok: true, version: string, beta: number | null } | { ok: false, reason: string }}
 */
export function validateTargetVersion(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) return { ok: false, reason: "target version is required" };
  const version = trimmed.startsWith("v") ? trimmed.slice(1) : trimmed;
  const parsed = parseReleaseVersion(version);
  if (!parsed) {
    return {
      ok: false,
      reason: `version ${JSON.stringify(raw)} must be <major>.<minor>.<patch> or <major>.<minor>.<patch>-beta.<n> (1..${MSI_FIELD_MAX})`,
    };
  }
  if (parsed.major > MSI_MAJOR_MINOR_MAX || parsed.minor > MSI_MAJOR_MINOR_MAX || parsed.patch > MSI_FIELD_MAX) {
    return {
      ok: false,
      reason: `version ${version} exceeds MSI version limits (major/minor <= ${MSI_MAJOR_MINOR_MAX}, patch <= ${MSI_FIELD_MAX})`,
    };
  }
  return { ok: true, version, beta: parsed.beta };
}

/**
 * Replace `[package]`'s `version = "..."` in a Cargo.toml while preserving all
 * comments, formatting, and dependency versions.
 *
 * @param {string} source
 * @param {string} nextVersion
 * @returns {string}
 */
export function rewriteCargoTomlVersion(source, nextVersion) {
  const eol = source.includes("\r\n") ? "\r\n" : "\n";
  const lines = source.split(/\r?\n/);
  let inPackage = false;
  let replaced = false;
  const out = lines.map((rawLine) => {
    const trimmed = rawLine.replace(/#.*$/, "").trim();
    if (/^\[[^\]]+\]$/.test(trimmed)) {
      inPackage = trimmed === "[package]";
      return rawLine;
    }
    if (inPackage && !replaced && /^\s*version\s*=\s*"[^"]*"/.test(rawLine)) {
      replaced = true;
      return rawLine.replace(/^(\s*version\s*=\s*)"[^"]*"/, `$1"${nextVersion}"`);
    }
    return rawLine;
  });
  if (!replaced) throw new Error("Cargo.toml has no [package] version field to update");
  return out.join(eol);
}

/**
 * Replace `version = "..."` inside the `[[package]]` block for `crateName` in a Cargo.lock.
 *
 * @param {string} source
 * @param {string} crateName
 * @param {string} nextVersion
 * @returns {string}
 */
export function rewriteCargoLockVersion(source, crateName, nextVersion) {
  const parts = source.split(/(?=^\[\[package\]\]\s*$)/m);
  let replaced = false;
  const updated = parts.map((chunk) => {
    if (!chunk.startsWith("[[package]]")) return chunk;
    const header = chunk.slice("[[package]]".length);
    const upToNextSection = header.split(/^\[/m)[0];
    const nameMatch = /^name\s*=\s*"([^"]*)"/m.exec(upToNextSection);
    if (!nameMatch || nameMatch[1] !== crateName) return chunk;
    if (!/^version\s*=\s*"[^"]*"/m.test(upToNextSection)) {
      throw new Error(`Cargo.lock block for ${crateName} has no version line`);
    }
    replaced = true;
    const rewrittenBody = upToNextSection.replace(/^(version\s*=\s*)"[^"]*"/m, `$1"${nextVersion}"`);
    return `[[package]]${rewrittenBody}${header.slice(upToNextSection.length)}`;
  });
  if (!replaced) throw new Error(`Cargo.lock has no [[package]] entry for ${crateName}`);
  return updated.join("");
}

/**
 * Replace the literal `version: "..."` line in `apps/mobile/app.config.ts`
 * without touching `runtimeVersion` or comments.
 *
 * @param {string} source
 * @param {string} nextVersion
 * @returns {string}
 */
export function rewriteMobileAppConfigVersion(source, nextVersion) {
  const eol = source.includes("\r\n") ? "\r\n" : "\n";
  const lines = source.split(/\r?\n/);
  let replaced = false;
  const out = lines.map((rawLine) => {
    if (replaced) return rawLine;
    const code = rawLine.replace(/\/\/.*$/, "").trim();
    if (/^version\s*:\s*"[^"]*"/.test(code)) {
      replaced = true;
      return rawLine.replace(/^(\s*version\s*:\s*)"[^"]*"/, `$1"${nextVersion}"`);
    }
    return rawLine;
  });
  if (!replaced) throw new Error("apps/mobile/app.config.ts has no version property to update");
  return out.join(eol);
}

/**
 * Replace `CFBundleShortVersionString` in an iOS Info.plist with a numeric `X.Y.Z` string.
 *
 * @param {string} source
 * @param {string} nextShortVersion
 * @returns {string}
 */
export function rewriteIosShortVersion(source, nextShortVersion) {
  const re = /(<key>CFBundleShortVersionString<\/key>\s*<string>)[^<]*(<\/string>)/;
  if (!re.test(source)) {
    throw new Error("Info.plist has no CFBundleShortVersionString entry to update");
  }
  return source.replace(re, `$1${nextShortVersion}$2`);
}

/**
 * Update a JSON file's string content with a transformer, preserving 2-space
 * formatting, line endings (LF or CRLF), and trailing newline.
 *
 * @param {string} source
 * @param {(doc: Record<string, unknown>) => void} mutate
 * @returns {string}
 */
function rewriteJson(source, mutate) {
  const eol = source.includes("\r\n") ? "\r\n" : "\n";
  const doc = /** @type {Record<string, unknown>} */ (JSON.parse(source));
  mutate(doc);
  const formatted = JSON.stringify(doc, null, 2).replace(/\n/g, eol);
  const trailingNewline = source.endsWith("\n") ? eol : "";
  return `${formatted}${trailingNewline}`;
}

/**
 * Promote `## [Unreleased]` in `CHANGELOG.md` into `## [<version>] - <date>`,
 * leaving a clean empty `## [Unreleased]` heading above it and updating Keep a
 * Changelog footer compare links when present.
 *
 * @param {string} markdown
 * @param {string} version
 * @param {string} date
 * @returns {string}
 */
export function promoteChangelog(markdown, version, date) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) {
    throw new Error(`--date must be YYYY-MM-DD, got ${JSON.stringify(date)}`);
  }
  const existing = extractNotes(markdown, version);
  if (existing.found) {
    throw new Error(`CHANGELOG.md already has a section for [${version}]`);
  }
  const eol = markdown.includes("\r\n") ? "\r\n" : "\n";
  const normalized = markdown.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  const unreleasedIndex = lines.findIndex((line) => /^##\s+\[Unreleased\]\s*$/.test(line));
  if (unreleasedIndex === -1) {
    throw new Error("CHANGELOG.md has no ## [Unreleased] heading to promote");
  }
  const FOOTER_LINK_RE = /^\[[^\]]+\]:\s+https?:\/\//;
  let nextHeading = lines.length;
  for (let i = unreleasedIndex + 1; i < lines.length; i += 1) {
    if (/^##\s+\[/.test(lines[i]) || FOOTER_LINK_RE.test(lines[i])) {
      nextHeading = i;
      break;
    }
  }
  const body = lines.slice(unreleasedIndex + 1, nextHeading).join("\n").trim();
  if (!body) {
    throw new Error("CHANGELOG.md ## [Unreleased] section is empty; nothing to promote");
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
  const promoted = [
    ...lines.slice(0, unreleasedIndex + 1),
    "",
    `## [${version}] - ${date}`,
    "",
    body,
    "",
    ...rest,
  ].join(eol);
  return promoted;
}

/**
 * Find hardcoded `/releases/tag/v...` links in release/install docs so the
 * maintainer is reminded which docs point at an older release tag.
 *
 * @param {string} root
 * @param {string} nextVersion
 * @returns {Array<{ file: string, line: number, tag: string }>}
 */
export function scanDocReleaseLinks(root, nextVersion) {
  /** @type {Array<{ file: string, line: number, tag: string }>} */
  const hits = [];
  const expectedTag = `v${nextVersion}`;
  for (const rel of DOC_LINK_FILES) {
    const full = path.join(root, rel);
    if (!existsSync(full)) continue;
    const lines = readFileSync(full, "utf8").split(/\r?\n/);
    lines.forEach((line, index) => {
      for (const match of line.matchAll(/\/releases\/tag\/(v[0-9]+\.[0-9]+\.[0-9]+(?:-beta\.[1-9][0-9]*)?)/g)) {
        if (match[1] !== expectedTag) {
          hits.push({ file: rel, line: index + 1, tag: match[1] });
        }
      }
    });
  }
  return hits;
}

/**
 * Write `content` to `filePath` atomically via temp file + rename in the same directory,
 * cleaning up the temp file if writing or renaming fails.
 *
 * @param {string} filePath
 * @param {string} content
 */
function writeAtomic(filePath, content) {
  const tmp = `${filePath}.tmp.${process.pid}.${Date.now()}`;
  try {
    writeFileSync(tmp, content, "utf8");
    renameSync(tmp, filePath);
  } catch (err) {
    try {
      unlinkSync(tmp);
    } catch {
      // ignore cleanup error
    }
    throw err;
  }
}

/**
 * Restore previously applied edits in reverse order after a write or post-check failure.
 *
 * @param {Array<{ file: string, before: string }>} applied
 */
function rollbackEdits(applied) {
  for (let i = applied.length - 1; i >= 0; i -= 1) {
    try {
      writeAtomic(applied[i].file, applied[i].before);
    } catch {
      // best-effort: keep restoring remaining files
    }
  }
}

/**
 * Plan (and optionally apply) a release version bump across `root`.
 *
 * @param {{ root: string, version: string, dryRun?: boolean, promoteChangelog?: boolean, date?: string }} options
 */
export function bumpReleaseVersion(options) {
  const { root, dryRun = false, promoteChangelog: doPromote = false } = options;
  const date = options.date ?? new Date().toISOString().slice(0, 10);
  const validated = validateTargetVersion(options.version);
  if (!validated.ok) {
    return {
      ok: false,
      version: null,
      dryRun,
      updated: /** @type {string[]} */ ([]),
      unchanged: /** @type {string[]} */ ([]),
      docReferences: /** @type {Array<{ file: string, line: number, tag: string }>} */ ([]),
      violations: [validated.reason],
    };
  }
  const version = validated.version;
  const isBeta = validated.beta !== null;
  const sources = defaultSources(root);

  /** @type {Array<{ file: string, rel: string, before: string, after: string }>} */
  const edits = [];
  const rel = (/** @type {string} */ file) => path.relative(root, file).split(path.sep).join("/");
  /**
   * @param {string} file
   * @param {(before: string) => string} transform
   */
  const plan = (file, transform) => {
    const before = readFileSync(file, "utf8");
    const after = transform(before);
    edits.push({ file, rel: rel(file), before, after });
  };

  // 1. package.json
  plan(sources.packagePath, (src) =>
    rewriteJson(src, (doc) => {
      doc.version = version;
    }),
  );

  // 2. src-tauri/tauri.conf.json (version + bundle.windows.wix.version + bundle.targets)
  plan(sources.tauriConfPath, (src) =>
    rewriteJson(src, (doc) => {
      doc.version = version;
      if (!doc.bundle || typeof doc.bundle !== "object" || Array.isArray(doc.bundle)) {
        doc.bundle = {};
      }
      const bundle = /** @type {Record<string, unknown>} */ (doc.bundle);
      bundle.targets = isBeta ? [...BETA_BUNDLE_TARGETS] : "all";
      const expectedWix = msiVersion(version);
      if (expectedWix !== null) {
        if (!bundle.windows || typeof bundle.windows !== "object" || Array.isArray(bundle.windows)) {
          bundle.windows = {};
        }
        const windows = /** @type {Record<string, unknown>} */ (bundle.windows);
        if (!windows.wix || typeof windows.wix !== "object" || Array.isArray(windows.wix)) {
          windows.wix = {};
        }
        const wix = /** @type {Record<string, unknown>} */ (windows.wix);
        wix.version = expectedWix;
      } else if (bundle.windows && typeof bundle.windows === "object" && !Array.isArray(bundle.windows)) {
        const windows = /** @type {Record<string, unknown>} */ (bundle.windows);
        if (windows.wix && typeof windows.wix === "object" && !Array.isArray(windows.wix)) {
          const wix = /** @type {Record<string, unknown>} */ (windows.wix);
          delete wix.version;
          if (Object.keys(wix).length === 0) delete windows.wix;
        }
        if (Object.keys(windows).length === 0) delete bundle.windows;
      }
    }),
  );

  // Discover internal crates under src-tauri/crates/<name>/ up front so their
  // lockfile entries can be updated in the same pass as src-tauri/Cargo.lock
  // and crates/<name>/Cargo.lock (never planning two edits for one file).
  const internalCrates = discoverInternalCrateManifests(root).map((manifest) => {
    const text = readFileSync(manifest, "utf8");
    const name = parseCargoTomlName(text);
    if (!name) throw new Error(`${rel(manifest)} has no [package] name`);
    return { manifest, name };
  });

  // 3. src-tauri/Cargo.toml & src-tauri/Cargo.lock
  plan(sources.cargoTomlPath, (src) => rewriteCargoTomlVersion(src, version));
  plan(sources.cargoLockPath, (src) => {
    let next = rewriteCargoLockVersion(src, CRATE_NAME, version);
    for (const crate of internalCrates) {
      if (parseCargoLockVersion(next, crate.name) !== null) {
        next = rewriteCargoLockVersion(next, crate.name, version);
      }
    }
    return next;
  });

  // 4. Companion crates under crates/<name>/ that track the app version: their
  // Cargo.lock records the app crate, or they are named in APP_VERSIONED_CRATES
  for (const lock of discoverCrateLocks(root)) {
    const lockText = readFileSync(lock, "utf8");
    const manifest = path.join(path.dirname(lock), "Cargo.toml");
    const manifestText = existsSync(manifest) ? readFileSync(manifest, "utf8") : null;
    if (!crateFollowsAppVersion(lockText, manifestText)) continue;
    const companionName = manifestText === null ? null : parseCargoTomlName(manifestText);
    if (manifestText !== null) plan(manifest, (src) => rewriteCargoTomlVersion(src, version));
    plan(lock, (src) => {
      let next = src;
      if (parseCargoLockVersion(next, CRATE_NAME) !== null) next = rewriteCargoLockVersion(next, CRATE_NAME, version);
      if (companionName && companionName !== CRATE_NAME && parseCargoLockVersion(next, companionName) !== null) {
        next = rewriteCargoLockVersion(next, companionName, version);
      }
      for (const crate of internalCrates) {
        if (parseCargoLockVersion(next, crate.name) !== null) {
          next = rewriteCargoLockVersion(next, crate.name, version);
        }
      }
      return next;
    });
  }

  // 4b. Internal crates under src-tauri/crates/<name>/ (manifest + own/fuzz Cargo.lock)
  for (const crate of internalCrates) {
    plan(crate.manifest, (src) => rewriteCargoTomlVersion(src, version));
    const ownLock = path.join(path.dirname(crate.manifest), "Cargo.lock");
    if (existsSync(ownLock)) {
      plan(ownLock, (src) =>
        parseCargoLockVersion(src, crate.name) !== null ? rewriteCargoLockVersion(src, crate.name, version) : src,
      );
    }
    const fuzzLock = path.join(path.dirname(crate.manifest), "fuzz", "Cargo.lock");
    if (existsSync(fuzzLock)) {
      plan(fuzzLock, (src) =>
        parseCargoLockVersion(src, crate.name) !== null ? rewriteCargoLockVersion(src, crate.name, version) : src,
      );
    }
  }

  // 4c. Workspace JS packages (`apps/*/package.json`, `packages/*/package.json`),
  // `apps/mobile/app.config.ts`, and numeric iOS Info.plist `CFBundleShortVersionString`
  for (const manifest of discoverWorkspacePackageManifests(root)) {
    plan(manifest, (src) =>
      rewriteJson(src, (doc) => {
        doc.version = version;
      }),
    );
  }
  const mobileAppConfig = path.join(root, MOBILE_APP_CONFIG_PATH);
  if (existsSync(mobileAppConfig)) {
    plan(mobileAppConfig, (src) => rewriteMobileAppConfigVersion(src, version));
  }
  const iosPlist = path.join(root, IOS_NSE_INFO_PLIST_PATH);
  const expectedIosShort = iosShortVersion(version);
  if (existsSync(iosPlist) && expectedIosShort !== null) {
    plan(iosPlist, (src) => rewriteIosShortVersion(src, expectedIosShort));
  }

  // 5. Discovered plugin manifests under plugins/<name>/
  const packages = discoverPluginPackages(root);
  if (packages.length === 0) {
    throw new Error("no plugins/<name>/ package directory found");
  }
  for (const dir of packages) {
    const required = path.join(dir, REQUIRED_PLUGIN_MANIFEST);
    plan(required, (src) =>
      rewriteJson(src, (doc) => {
        doc.version = version;
      }),
    );
    for (const optional of OPTIONAL_PLUGIN_MANIFESTS) {
      const file = path.join(dir, optional);
      if (!existsSync(file)) continue;
      plan(file, (src) =>
        rewriteJson(src, (doc) => {
          doc.version = version;
        }),
      );
    }
  }

  // 6. Optional version fields in root marketplace manifests
  for (const relPath of MARKETPLACE_MANIFESTS) {
    const file = path.join(root, relPath);
    if (!existsSync(file)) continue;
    const raw = readFileSync(file, "utf8");
    const parsed = /** @type {{ version?: unknown, metadata?: { version?: unknown }, plugins?: unknown }} */ (JSON.parse(raw));
    const hasTop = typeof parsed.version === "string";
    const hasMeta = Boolean(parsed.metadata && typeof parsed.metadata === "object" && typeof parsed.metadata.version === "string");
    const hasPlugin = Array.isArray(parsed.plugins) && parsed.plugins.some((p) => p && typeof p === "object" && typeof p.version === "string");
    if (!hasTop && !hasMeta && !hasPlugin) continue;
    plan(file, (src) =>
      rewriteJson(src, (doc) => {
        if (typeof doc.version === "string") doc.version = version;
        if (doc.metadata && typeof doc.metadata === "object" && !Array.isArray(doc.metadata)) {
          const meta = /** @type {Record<string, unknown>} */ (doc.metadata);
          if (typeof meta.version === "string") meta.version = version;
        }
        if (Array.isArray(doc.plugins)) {
          for (const entry of doc.plugins) {
            if (entry && typeof entry === "object" && typeof entry.version === "string") {
              entry.version = version;
            }
          }
        }
      }),
    );
  }

  // 7. Optional CHANGELOG.md promotion + automated release notes & README channel sync
  /** @type {string[]} */
  const changesetsToConsume = [];
  if (doPromote) {
    const changelogPath = path.join(root, "CHANGELOG.md");
    const hasChangesetsConfig = existsSync(path.join(root, ".changesets", "config.json"));
    let promotedChangelog = "";
    if (hasChangesetsConfig) {
      const config = loadConfig(root);
      const entries = readChangesets(root);
      for (const entry of entries) changesetsToConsume.push(path.join(root, entry.file));
      plan(changelogPath, (src) => {
        promotedChangelog = buildPromotedChangelog({
          markdown: src,
          config,
          version,
          date,
          entries,
        });
        return promotedChangelog;
      });
      const notes = extractNotes(promotedChangelog, version);
      const { abs: releaseNotesAbs } = resolveReleaseNotesPath(root, config, version);
      const existingNotes = existsSync(releaseNotesAbs) ? readFileSync(releaseNotesAbs, "utf8") : null;
      if (existingNotes === null || existingNotes.includes(RELEASE_NOTES_HEADER_START)) {
        const afterNotes = renderReleaseNotesDoc({
          existing: existingNotes,
          config,
          version,
          date,
          changelogBody: notes.found ? notes.body : "",
        });
        edits.push({
          file: releaseNotesAbs,
          rel: rel(releaseNotesAbs),
          before: existingNotes ?? "",
          after: afterNotes,
        });
      }
      if (config.updateReadmeChannel) {
        const readmePath = path.join(root, "README.md");
        if (existsSync(readmePath)) {
          const readmeSrc = readFileSync(readmePath, "utf8");
          if (readmeSrc.includes(README_CHANNEL_START)) {
            plan(readmePath, (src) => renderReadme({ readme: src, config, version, date }));
          }
        }
      }
    } else {
      plan(changelogPath, (src) => promoteChangelog(src, version, date));
    }
  }

  const updated = edits.filter((e) => e.before !== e.after).map((e) => e.rel);
  const unchanged = edits.filter((e) => e.before === e.after).map((e) => e.rel);

  /** @type {Array<{ file: string, before: string }>} */
  const applied = [];
  if (!dryRun) {
    try {
      for (const edit of edits) {
        if (edit.before !== edit.after) {
          writeAtomic(edit.file, edit.after);
          applied.push(edit);
        }
      }
    } catch (err) {
      rollbackEdits(applied);
      throw err;
    }
  }

  /** @type {string[]} */
  const violations = [];
  if (!dryRun) {
    const check = runVersionCheck({ sources, tag: `v${version}` });
    if (!check.ok) {
      rollbackEdits(applied);
      violations.push(...check.violations);
    } else if (changesetsToConsume.length > 0) {
      for (const file of changesetsToConsume) {
        if (existsSync(file)) unlinkSync(file);
      }
    }
  }

  const docReferences = scanDocReleaseLinks(root, version);

  return {
    ok: violations.length === 0,
    version,
    tag: `v${version}`,
    channel: isBeta ? "beta" : "stable",
    wixVersion: msiVersion(version),
    bundleTargets: isBeta ? [...BETA_BUNDLE_TARGETS] : "all",
    dryRun,
    updated,
    unchanged,
    docReferences,
    violations,
  };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  let root = REPO_ROOT;
  /** @type {string | null} */
  let version = null;
  let dryRun = false;
  let promote = false;
  /** @type {string | undefined} */
  let date;
  let json = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    /** @param {string} flag */
    const next = (flag) => {
      const value = argv[++i];
      if (value === undefined) throw new Error(`${flag} requires a value`);
      return value;
    };
    if (arg === "--dry-run") dryRun = true;
    else if (arg === "--promote-changelog") promote = true;
    else if (arg === "--json") json = true;
    else if (arg === "--root") root = path.resolve(next(arg));
    else if (arg === "--date") date = next(arg);
    else if (arg.startsWith("-")) throw new Error(`unknown argument: ${arg}`);
    else if (version === null) version = arg;
    else throw new Error(`unexpected positional argument: ${arg}`);
  }

  if (version === null) throw new Error("missing target version (expected X.Y.Z or X.Y.Z-beta.N)");
  return { root, version, dryRun, promoteChangelog: promote, date, json };
}

export function usage() {
  return formatUsage({
    name: "bump-release-version",
    summary: "Bump every app, crate, lockfile, and plugin manifest to one release version and toggle beta/stable MSI & bundle targets.",
    flags: [
      { flag: "<version>", description: "target version: X.Y.Z or X.Y.Z-beta.N (leading v accepted)" },
      { flag: "--dry-run", description: "compute and report planned edits without modifying files" },
      { flag: "--promote-changelog", description: "promote CHANGELOG.md ## [Unreleased] into ## [<version>] - <date>" },
      { flag: "--date <YYYY-MM-DD>", description: "release date for --promote-changelog (default: today UTC)" },
      { flag: "--root <dir>", description: "repository root to resolve manifests from" },
      { flag: "--json", description: "print machine-readable JSON result" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 bumped (or dry-run valid) · 1 invalid version or post-check violation · 2 bad arguments or internal error",
  });
}

/** @param {ReturnType<typeof bumpReleaseVersion>} result */
export function formatReport(result) {
  const mode = result.dryRun ? "Dry run" : "Bumped";
  const lines = [`Release version bump (${mode}: ${result.version ?? "<invalid>"})`, ""];
  if (result.ok) {
    lines.push(`  channel        : ${result.channel}`);
    lines.push(`  wix.version    : ${result.wixVersion ?? "<removed (stable)>"}`);
    lines.push(`  bundle.targets : ${JSON.stringify(result.bundleTargets)}`);
    lines.push("", `  ${result.dryRun ? "would update" : "updated"} (${result.updated.length}):`);
    for (const file of result.updated) lines.push(`    - ${file}`);
    if (result.unchanged.length > 0) {
      lines.push("", `  already at ${result.version} (${result.unchanged.length}):`);
      for (const file of result.unchanged) lines.push(`    - ${file}`);
    }
    if (result.docReferences.length > 0) {
      lines.push("", "  advisory — docs linking to another release tag:");
      for (const ref of result.docReferences) {
        lines.push(`    - ${ref.file}:${ref.line} (${ref.tag})`);
      }
    }
    lines.push(
      "",
      result.dryRun
        ? `OK: dry run for ${result.version} is valid (no files written).`
        : `OK: bumped and verified all version sources at ${result.version} (${result.tag}).`,
    );
  } else {
    lines.push("  violations:");
    for (const v of result.violations) lines.push(`    - ${v}`);
    lines.push("", "FAIL: version bump refused.");
  }
  return lines.join("\n");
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
    console.error(`bump-release-version: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  let result;
  try {
    result = bumpReleaseVersion(opts);
  } catch (err) {
    console.error(`bump-release-version: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
  if (opts.json) console.log(JSON.stringify(result, null, 2));
  else console.log(formatReport(result));
  return result.ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
