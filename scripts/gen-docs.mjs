#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Deterministic stack-manifest documentation generator and parity checker.
 *
 * Reads:
 *   - protocols/release-train/v1.json
 *   - protocols/schema-versions/v1.json
 *
 * Renders marker-delimited sections across DevCouncil, Manvi, GitPulse, and
 * Jarvis without touching surrounding human-authored prose, and validates in
 * `--check` mode that no tracked file has drifted blocks, stale schema numbers,
 * 404/unpublished installer URLs, or false `go.mod` replace claims.
 *
 * Usage:
 *   node scripts/stack-docs.mjs [--repo DevCouncil|Manvi|GitPulse|Jarvis] [--root DIR] [--manifest-root DIR] [--check]
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
export const DEFAULT_ROOT = path.resolve(__dirname, "..");

const VALID_REPOS = ["DevCouncil", "Manvi", "GitPulse", "Jarvis"];

/** @param {string} filePath */
function readUtf8(filePath) {
  return fs.readFileSync(filePath, "utf8").replace(/\r\n/g, "\n");
}

/**
 * @typedef {{
 *   repo: string,
 *   published_tag: string | null,
 *   target_tag: string,
 *   published_installers_available: boolean,
 *   published_assets_complete: boolean,
 * }} RepoEntry
 * @typedef {{ has_replace_directives: boolean, note: string }} GoModFacts
 * @typedef {{
 *   DevCouncil: RepoEntry & { go_mod: GoModFacts },
 *   Manvi: RepoEntry & { go_mod: GoModFacts },
 *   GitPulse: RepoEntry & { published_platforms: string[], target_platforms: string[] },
 *   Jarvis: RepoEntry,
 * }} StackRepos
 * @typedef {{
 *   devmap_store_current: number,
 *   min_reader_schema_version: number,
 *   extraction_schema_version: string,
 *   dc_store_schema: number,
 *   workbench_schema: number,
 *   host_contract_version: number,
 *   dc_verify_schema: number,
 * }} StackSchemas
 * @typedef {{ train: unknown, schemaVersions: unknown, schemas: StackSchemas, repos: StackRepos }} StackManifest
 */

/**
 * Load and cross-validate `protocols/release-train/v1.json` and
 * `protocols/schema-versions/v1.json` from `manifestRoot`.
 *
 * @param {string} [manifestRoot]
 * @returns {StackManifest}
 */
export function loadStackManifest(manifestRoot = DEFAULT_ROOT) {
  const trainPath = path.join(manifestRoot, "protocols/release-train/v1.json");
  const schemaPath = path.join(manifestRoot, "protocols/schema-versions/v1.json");
  const train = JSON.parse(readUtf8(trainPath));
  const schemaVersions = JSON.parse(readUtf8(schemaPath));

  if (train.schema_version !== 1) {
    throw new Error(`Unsupported release-train manifest schema_version: ${train.schema_version}`);
  }
  if (!Array.isArray(train.release_order) || train.release_order.join(",") !== VALID_REPOS.join(",")) {
    throw new Error(
      `release-train/v1.json release_order must be ${JSON.stringify(VALID_REPOS)}; got ${JSON.stringify(train.release_order)}`,
    );
  }

  const expectedSchemas = {
    devmap_store_current: schemaVersions?.devmap_store?.current_schema_version,
    min_reader_schema_version: schemaVersions?.devmap_store?.min_reader_schema_version,
    extraction_schema_version: String(schemaVersions?.devmap_formats?.extraction_schema_version ?? ""),
    dc_store_schema: schemaVersions?.dc_store?.schema_version,
    workbench_schema: schemaVersions?.dc_store?.workbench_schema,
    host_contract_version: schemaVersions?.devmap_formats?.host_contract_version,
    dc_verify_schema: schemaVersions?.dc_verify?.schema_version,
  };

  for (const [key, val] of Object.entries(expectedSchemas)) {
    if (val === undefined || val === null || val === "") {
      throw new Error(`protocols/schema-versions/v1.json is missing ${key}`);
    }
    if (train.schemas?.[key] !== val) {
      throw new Error(
        `protocols/release-train/v1.json schemas.${key} (${train.schemas?.[key]}) disagrees with protocols/schema-versions/v1.json (${val})`,
      );
    }
  }

  for (const name of VALID_REPOS) {
    if (!train.repositories?.[name]) {
      throw new Error(`protocols/release-train/v1.json missing repositories.${name}`);
    }
  }

  return {
    train,
    schemaVersions,
    schemas: expectedSchemas,
    repos: train.repositories,
  };
}

/**
 * Auto-detect which of the four stack repositories lives at `root`.
 */
export function detectRepoName(root = DEFAULT_ROOT) {
  if (fs.existsSync(path.join(root, "backend/go_orchestrator/cmd/devcouncil/main.go"))) {
    return "DevCouncil";
  }
  if (fs.existsSync(path.join(root, "manvi/go.mod"))) {
    return "Manvi";
  }
  if (fs.existsSync(path.join(root, "src-tauri/src/tool_install/release.rs"))) {
    return "GitPulse";
  }
  if (fs.existsSync(path.join(root, "cmd/jarvis")) || fs.existsSync(path.join(root, "upstream.lock.json"))) {
    return "Jarvis";
  }
  throw new Error(`Could not auto-detect stack repository at ${root}; pass --repo`);
}

/**
 * @param {string} id
 * @param {string} [style]
 */
function markerDelimiters(id, style = "html") {
  if (style === "shell") {
    return {
      begin: `# BEGIN GENERATED: ${id}`,
      end: `# END GENERATED: ${id}`,
    };
  }
  if (style === "rustdoc") {
    return {
      begin: `/// BEGIN GENERATED: ${id}`,
      end: `/// END GENERATED: ${id}`,
    };
  }
  return {
    begin: `<!-- BEGIN GENERATED: ${id} -->`,
    end: `<!-- END GENERATED: ${id} -->`,
  };
}

/**
 * @param {string} doc
 * @param {string} id
 * @param {string} body
 * @param {string} [style]
 */
export function replaceGeneratedBlock(doc, id, body, style = "html") {
  const { begin, end } = markerDelimiters(id, style);
  const startIdx = doc.indexOf(begin);
  if (startIdx < 0) {
    return { updated: doc, missing: true, begin, end };
  }
  const lineStart = doc.lastIndexOf("\n", startIdx) + 1;
  const indent = doc.slice(lineStart, startIdx);
  const afterBegin = startIdx + begin.length;
  const endIdx = doc.indexOf(end, afterBegin);
  if (endIdx < 0) {
    return { updated: doc, missing: true, begin, end };
  }
  const endLineStart = doc.lastIndexOf("\n", endIdx) + 1;
  const indentedBody = indent
    ? body
        .split("\n")
        .map((line) => (line.length > 0 ? `${indent}${line}` : line))
        .join("\n")
    : body;
  const updated = `${doc.slice(0, afterBegin)}\n${indentedBody}\n${doc.slice(endLineStart)}`;
  return { updated, missing: false, begin, end };
}

// ---------------------------------------------------------------------------
// Section renderers driven by release-train/v1.json + schema-versions/v1.json
// ---------------------------------------------------------------------------

/** @param {StackManifest} manifest */
function renderDevcouncilPrebuiltInstall(manifest) {
  const dc = manifest.repos.DevCouncil;
  if (dc.published_installers_available && dc.published_tag) {
    return [
      `Published release: \`${dc.published_tag}\` (includes prebuilt \`devmap-cli-installer.sh\` and \`devmap-cli-installer.ps1\`).`,
      "",
      "macOS and Linux:",
      "",
      "```bash",
      `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/${dc.repo}/releases/download/${dc.published_tag}/devmap-cli-installer.sh | sh`,
      "```",
      "",
      "Windows (PowerShell):",
      "",
      "```powershell",
      `powershell -ExecutionPolicy Bypass -c "irm https://github.com/${dc.repo}/releases/download/${dc.published_tag}/devmap-cli-installer.ps1 | iex"`,
      "```",
    ].join("\n");
  }
  return [
    `> **Release status:** The latest published GitHub Release (\`${dc.published_tag}\`) omits \`devmap-cli-installer.sh\` and \`devmap-cli-installer.ps1\`. Prebuilt installer URLs will be promoted here automatically once \`${dc.target_tag}\` publishes verified installer assets. Until then, install from source or Cargo:`,
    "",
    "macOS and Linux (from a clone or Cargo):",
    "",
    "```bash",
    `cargo install --git https://github.com/${dc.repo}.git --locked devmap-cli`,
    "```",
    "",
    "Windows (PowerShell):",
    "",
    "```powershell",
    `cargo install --git https://github.com/${dc.repo}.git --locked devmap-cli`,
    "```",
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderDevcouncilQuickstartInstall(manifest) {
  const dc = manifest.repos.DevCouncil;
  if (dc.published_installers_available && dc.published_tag) {
    return [
      "```bash",
      `# macOS / Linux (${dc.published_tag})`,
      `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/${dc.repo}/releases/download/${dc.published_tag}/devmap-cli-installer.sh | sh`,
      "```",
      "",
      "```powershell",
      `# Windows (${dc.published_tag})`,
      `powershell -ExecutionPolicy Bypass -c "irm https://github.com/${dc.repo}/releases/download/${dc.published_tag}/devmap-cli-installer.ps1 | iex"`,
      "```",
    ].join("\n");
  }
  return [
    `> **Release status:** Published release \`${dc.published_tag}\` does not include \`devmap-cli-installer.sh\` or \`devmap-cli-installer.ps1\` (they ship with \`${dc.target_tag}\`). Install with Cargo or \`scripts/install.sh\` until \`${dc.target_tag}\` is published:`,
    "",
    "```bash",
    "# macOS / Linux",
    `cargo install --git https://github.com/${dc.repo}.git --locked devmap-cli`,
    "```",
    "",
    "```powershell",
    "# Windows",
    `cargo install --git https://github.com/${dc.repo}.git --locked devmap-cli`,
    "```",
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderLeaseWorkbenchSchema(manifest) {
  const s = manifest.schemas;
  return [
    `The workbench profile database (\`work_meta.version\`, distinct from the`,
    `repository lease store above; currently at \`WORKBENCH_SCHEMA = ${s.workbench_schema}\` in`,
    `\`rust/dc-store/src/workbench/mod.rs\`, \`dc-store\` schema \`${s.dc_store_schema}\`, \`MIN_READER_SCHEMA_VERSION = ${s.min_reader_schema_version}\`, host contract \`${s.host_contract_version}\`) reached schema 12 with refinement proposals.`,
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderDevcouncilV025Schemas(manifest) {
  const s = manifest.schemas;
  return [
    `Current \`main\` stack schemas (\`protocols/schema-versions/v1.json\`):`,
    `extraction **${s.extraction_schema_version}** (\`rust/devmap-extract/src/cache.rs\`),`,
    `store **${s.devmap_store_current}** with \`MIN_READER_SCHEMA_VERSION\` **${s.min_reader_schema_version}** (\`rust/devmap-store/src/schema.rs\`),`,
    `workbench **${s.workbench_schema}** (\`rust/dc-store/src/workbench/mod.rs\`),`,
    `\`dc-store\` **${s.dc_store_schema}** (\`rust/dc-store/src/lib.rs\`),`,
    `and host contract **${s.host_contract_version}**.`,
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderManviWireContract(manifest) {
  const s = manifest.schemas;
  return `> **Wire contract requirement:** MANVI requires **DevCouncil** analysis binaries (\`devmap\` host contract v${s.host_contract_version}, \`MIN_READER_SCHEMA_VERSION\` ${s.min_reader_schema_version}, \`dc-store\` schema ${s.dc_store_schema}, workbench schema ${s.workbench_schema}, and \`dcverify\` schema v${s.dc_verify_schema}) built from the DevCouncil commit pinned in \`scripts/module-pins.txt\` (or a newer compatible release). Older binaries are rejected fail-closed by \`manvi doctor\`, rigor checks, and code-graph queries.`;
}

/** @param {StackManifest} manifest */
function renderManviWorkbenchVersion(manifest) {
  const s = manifest.schemas;
  return [
    `A \`dcstore\` build that reports its profile schema answers \`dcstore --version\``,
    `with \`{"ok":true,"id":"dcstore","component":"dc-store","version":"…","workbench_schema":${s.workbench_schema}}\`;`,
    `earlier builds report earlier schema versions or omit \`workbench_schema\`.`,
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderManviInstallRecoveryPrebuilt(manifest) {
  const dc = manifest.repos.DevCouncil;
  if (dc.published_installers_available && dc.published_tag) {
    return [
      `echo "Install prebuilt devmap for \${pprc_tag} (no Rust toolchain required):" >&2`,
      `echo "  curl --proto '=https' --tlsv1.2 -LsSf https://github.com/${dc.repo}/releases/download/\${pprc_tag}/devmap-cli-installer.sh | sh" >&2`,
    ].join("\n");
  }
  return [
    `echo "Note: published DevCouncil ${dc.published_tag} omits devmap-cli-installer.sh (prebuilt installers ship with ${dc.target_tag}); use Cargo below for \${pprc_tag}:" >&2`,
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderManviV010StackCompat(manifest) {
  const s = manifest.schemas;
  const manvi = manifest.repos.Manvi;
  const dc = manifest.repos.DevCouncil;
  return [
    `> **Stack manifest parity (\`protocols/release-train/v1.json\`):**`,
    `> - Published Manvi tag: \`${manvi.published_tag}\` · Target release: \`${manvi.target_tag}\` (paired with DevCouncil \`${dc.target_tag}\`; published DevCouncil is \`${dc.published_tag}\`).`,
    `> - Current \`main\` schemas: workbench schema **${s.workbench_schema}**, \`dc-store\` schema **${s.dc_store_schema}**, \`MIN_READER_SCHEMA_VERSION\` **${s.min_reader_schema_version}** (DevMap store **${s.devmap_store_current}**), host contract **${s.host_contract_version}**, \`dcverify\` schema **${s.dc_verify_schema}**.`,
    `> - Dependency fact: ${manvi.go_mod.note}`,
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderGitpulseReadmeDownloadLink(manifest) {
  const gp = manifest.repos.GitPulse;
  if (gp.published_tag) {
    return `[Download ${gp.published_tag}](https://github.com/${gp.repo}/releases/tag/${gp.published_tag}) ·`;
  }
  return `[Releases](https://github.com/${gp.repo}/releases) ·`;
}

/** @param {StackManifest} manifest */
function renderGitpulseReadmeReleaseStatus(manifest) {
  const gp = manifest.repos.GitPulse;
  if (gp.published_tag === gp.target_tag && gp.published_assets_complete) {
    return `Waylode ${gp.published_tag} is published as [\`${gp.published_tag}\`](https://github.com/${gp.repo}/releases/tag/${gp.published_tag}), a GitHub release for ${gp.target_platforms.join(", ")}.`;
  }
  return `The latest published GitHub pre-release is [\`${gp.published_tag}\`](https://github.com/${gp.repo}/releases/tag/${gp.published_tag}) (${gp.published_platforms.join(", ")} only). \`${gp.target_tag}\` (adding ${gp.target_platforms.join(", ")} installers) is not yet published on GitHub Releases; see [Releases](https://github.com/${gp.repo}/releases) for current downloads.`;
}

/** @param {StackManifest} manifest */
function renderGitpulseReadmeManviInstall(manifest) {
  const manvi = manifest.repos.Manvi;
  return [
    `4. Install Manvi (\`manvi\` policy harness, workbench host, and managed agent runner):`,
    `   - ${manvi.go_mod.note} Install directly or from a local \`Manvi\` checkout:`,
    `     \`\`\`sh`,
    `     go -C Manvi/manvi install ./cmd/manvi`,
    `     \`\`\``,
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderGitpulseInstallSchemaCompat(manifest) {
  const s = manifest.schemas;
  return `(The \`dc-store\` vendored in this tree is store schema ${s.dc_store_schema} with workbench schema ${s.workbench_schema}; DevMap requires \`MIN_READER_SCHEMA_VERSION\` ${s.min_reader_schema_version} and host contract ${s.host_contract_version}.)`;
}

/** @param {StackManifest} manifest */
function renderGitpulseV020StackStatus(manifest) {
  const s = manifest.schemas;
  const gp = manifest.repos.GitPulse;
  const dc = manifest.repos.DevCouncil;
  const manvi = manifest.repos.Manvi;
  const pubLine =
    gp.published_tag === gp.target_tag && gp.published_assets_complete
      ? `Published release: [\`${gp.published_tag}\`](https://github.com/${gp.repo}/releases/tag/${gp.published_tag}) (${gp.target_platforms.join(", ")}).`
      : `Latest published GitHub pre-release: [\`${gp.published_tag}\`](https://github.com/${gp.repo}/releases/tag/${gp.published_tag}) (${gp.published_platforms.join(", ")} only); \`${gp.target_tag}\` is pending cross-platform release publication.`;
  return [
    `> **Stack manifest parity (\`protocols/release-train/v1.json\`):**`,
    `> - ${pubLine}`,
    `> - Current \`main\` schemas: workbench schema **${s.workbench_schema}**, \`dc-store\` schema **${s.dc_store_schema}**, \`MIN_READER_SCHEMA_VERSION\` **${s.min_reader_schema_version}** (DevMap store **${s.devmap_store_current}**), and host contract **${s.host_contract_version}**.`,
    `> - Upstream published tags: DevCouncil \`${dc.published_tag}\` (target \`${dc.target_tag}\`), Manvi \`${manvi.published_tag}\` (target \`${manvi.target_tag}\`).`,
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderGitpulseReleaseRsCompat(manifest) {
  const s = manifest.schemas;
  const dc = manifest.repos.DevCouncil;
  const manvi = manifest.repos.Manvi;
  return [
    `/// - devmap: the latest published release, ${dc.published_tag}, writes store schema 22 and this`,
    `///   reader requires at least ${s.min_reader_schema_version} (\`MIN_READER_SCHEMA_VERSION\`) and host contract ${s.host_contract_version}.`,
    `/// - Manvi: the latest published release, ${manvi.published_tag}, was built against DevCouncil`,
    `///   \`97741aec\`, whose dc-store is schema 9 with no workbench schema; this`,
    `///   build's profile is dc-store ${s.dc_store_schema} / workbench ${s.workbench_schema}, and the profile migrates`,
    `///   one way, so that Manvi would be a stale reader of the shared task store.`,
    // Ends the list, so the END marker after it is not read as a lazy
    // continuation of its last item (clippy::doc_lazy_continuation).
    "///",
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderJarvisReadmeReleaseCommands(manifest) {
  const jarvis = manifest.repos.Jarvis;
  const tag = jarvis.published_tag || jarvis.target_tag;
  const statusNote = jarvis.published_tag
    ? `Published Jarvis release tag: \`${jarvis.published_tag}\`.`
    : `No GitHub Release is published for Jarvis yet (target release tag: \`${jarvis.target_tag}\`).`;
  return [
    statusNote,
    "",
    "```sh",
    `go run ./cmd/dev build --release --version ${tag}`,
    "go run ./cmd/dev bundle-sources",
    `go run ./cmd/dev release-evidence --version ${tag}`,
    `go run ./cmd/dev package --version ${tag}`,
    "```",
  ].join("\n");
}

/** @param {StackManifest} manifest */
function renderJarvisReadmeGomodFacts(manifest) {
  const s = manifest.schemas;
  const dc = manifest.repos.DevCouncil;
  const manvi = manifest.repos.Manvi;
  return `The generated local \`go.work\` is ignored and wires the pinned sibling checkouts together: ${manvi.go_mod.note} ${dc.go_mod.note} Current stack schemas require workbench schema ${s.workbench_schema}, \`MIN_READER_SCHEMA_VERSION\` ${s.min_reader_schema_version}, and host contract ${s.host_contract_version}.`;
}

// ---------------------------------------------------------------------------
// Target definitions per repository
// ---------------------------------------------------------------------------

/**
 * @param {string} repoName
 * @param {StackManifest} manifest
 */
export function getTargetsForRepo(repoName, manifest) {
  switch (repoName) {
    case "DevCouncil":
      return [
        {
          relPath: "README.md",
          style: "html",
          sections: [["devcouncil-prebuilt-install", renderDevcouncilPrebuiltInstall(manifest)]],
        },
        {
          relPath: "docs/quickstart.md",
          style: "html",
          sections: [["devcouncil-quickstart-install", renderDevcouncilQuickstartInstall(manifest)]],
        },
        {
          relPath: "backend/contracts/lease.schema.md",
          style: "html",
          sections: [["lease-workbench-schema", renderLeaseWorkbenchSchema(manifest)]],
        },
        {
          relPath: "docs/releases/v0.2.5.md",
          style: "html",
          sections: [["devcouncil-v025-schemas", renderDevcouncilV025Schemas(manifest)]],
        },
      ];
    case "Manvi":
      return [
        {
          relPath: "README.md",
          style: "html",
          sections: [["manvi-wire-contract", renderManviWireContract(manifest)]],
        },
        {
          relPath: "docs/WORKBENCH.md",
          style: "html",
          sections: [["manvi-workbench-version", renderManviWorkbenchVersion(manifest)]],
        },
        {
          relPath: "contracts/lease.schema.md",
          style: "html",
          sections: [["lease-workbench-schema", renderLeaseWorkbenchSchema(manifest)]],
        },
        {
          relPath: "scripts/install.sh",
          style: "shell",
          sections: [["manvi-install-recovery-prebuilt", renderManviInstallRecoveryPrebuilt(manifest)]],
        },
        {
          relPath: "docs/releases/v0.1.0.md",
          style: "html",
          sections: [["manvi-v010-stack-compat", renderManviV010StackCompat(manifest)]],
        },
      ];
    case "GitPulse":
      return [
        {
          relPath: "README.md",
          style: "html",
          sections: [
            ["gitpulse-readme-download-link", renderGitpulseReadmeDownloadLink(manifest)],
            ["gitpulse-readme-release-status", renderGitpulseReadmeReleaseStatus(manifest)],
            ["gitpulse-readme-manvi-install", renderGitpulseReadmeManviInstall(manifest)],
          ],
        },
        {
          relPath: "docs/INSTALLATION.md",
          style: "html",
          sections: [["gitpulse-install-schema-compat", renderGitpulseInstallSchemaCompat(manifest)]],
        },
        {
          relPath: "contracts/lease.schema.md",
          style: "html",
          sections: [["lease-workbench-schema", renderLeaseWorkbenchSchema(manifest)]],
        },
        {
          relPath: "docs/RELEASE_NOTES_v0.2.0.md",
          style: "html",
          sections: [["gitpulse-v020-stack-status", renderGitpulseV020StackStatus(manifest)]],
        },
        {
          relPath: "src-tauri/src/tool_install/release.rs",
          style: "rustdoc",
          sections: [["gitpulse-release-rs-compat", renderGitpulseReleaseRsCompat(manifest)]],
        },
      ];
    case "Jarvis":
      return [
        {
          relPath: "README.md",
          style: "html",
          sections: [
            ["jarvis-readme-release-commands", renderJarvisReadmeReleaseCommands(manifest)],
            ["jarvis-readme-gomod-facts", renderJarvisReadmeGomodFacts(manifest)],
          ],
        },
      ];
    default:
      throw new Error(`Unknown repository name: ${repoName} (expected one of ${VALID_REPOS.join(", ")})`);
  }
}

// ---------------------------------------------------------------------------
// Stale-claim parity checks (detects drift even before markers exist)
// ---------------------------------------------------------------------------

/**
 * @param {string} repoName
 * @param {string} root
 * @param {StackManifest} manifest
 */
export function checkStaleClaims(repoName, root, manifest) {
  const issues = [];
  const s = manifest.schemas;
  const dc = manifest.repos.DevCouncil;
  const manvi = manifest.repos.Manvi;
  const gp = manifest.repos.GitPulse;
  const jarvis = manifest.repos.Jarvis;

  const readIfExists = (/** @type {string} */ relPath) => {
    const abs = path.join(root, relPath);
    if (!fs.existsSync(abs)) {
      issues.push(`${relPath}: expected tracked file is missing`);
      return null;
    }
    return readUtf8(abs);
  };

  if (repoName === "DevCouncil") {
    for (const rel of ["README.md", "docs/quickstart.md"]) {
      const text = readIfExists(rel);
      if (!text) continue;
      if (!dc.published_installers_available) {
        if (/releases\/latest\/download\/devmap-cli-installer\.(sh|ps1)/.test(text)) {
          issues.push(
            `${rel}: links to unpublished 404 devmap-cli-installer.{sh,ps1} under /releases/latest/download/ (published release ${dc.published_tag} omits both files)`,
          );
        }
      }
    }
    const lease = readIfExists("backend/contracts/lease.schema.md");
    if (lease) {
      for (const m of lease.matchAll(/WORKBENCH_SCHEMA\s*=\s*(\d+)/g)) {
        if (Number(m[1]) !== s.workbench_schema) {
          issues.push(
            `backend/contracts/lease.schema.md: cites WORKBENCH_SCHEMA = ${m[1]}, expected ${s.workbench_schema}`,
          );
        }
      }
    }
    const v025 = readIfExists("docs/releases/v0.2.5.md");
    if (v025) {
      if (!v025.includes(`workbench **${s.workbench_schema}**`) || !v025.includes(`host contract **${s.host_contract_version}**`)) {
        issues.push(
          `docs/releases/v0.2.5.md: missing current stack schema summary (workbench ${s.workbench_schema}, MIN_READER_SCHEMA_VERSION ${s.min_reader_schema_version}, host contract ${s.host_contract_version})`,
        );
      }
    }
  } else if (repoName === "Manvi") {
    const readme = readIfExists("README.md");
    if (readme) {
      for (const m of readme.matchAll(/host contract v(\d+)/g)) {
        if (Number(m[1]) !== s.host_contract_version) {
          issues.push(`README.md: cites devmap host contract v${m[1]}, expected v${s.host_contract_version}`);
        }
      }
    }
    const wb = readIfExists("docs/WORKBENCH.md");
    if (wb) {
      for (const m of wb.matchAll(/"workbench_schema"\s*:\s*(\d+)/g)) {
        if (Number(m[1]) !== s.workbench_schema) {
          issues.push(`docs/WORKBENCH.md: cites "workbench_schema":${m[1]}, expected ${s.workbench_schema}`);
        }
      }
    }
    const lease = readIfExists("contracts/lease.schema.md");
    if (lease) {
      for (const m of lease.matchAll(/WORKBENCH_SCHEMA\s*=\s*(\d+)/g)) {
        if (Number(m[1]) !== s.workbench_schema) {
          issues.push(`contracts/lease.schema.md: cites WORKBENCH_SCHEMA = ${m[1]}, expected ${s.workbench_schema}`);
        }
      }
    }
    const installSh = readIfExists("scripts/install.sh");
    if (installSh && !dc.published_installers_available) {
      if (/releases\/download\/\$\{pprc_tag\}\/devmap-cli-installer\.sh/.test(installSh)) {
        issues.push(
          `scripts/install.sh: prints 404 devmap-cli-installer.sh recovery command while published DevCouncil ${dc.published_tag} omits devmap-cli-installer.sh`,
        );
      }
    }
    const v010 = readIfExists("docs/releases/v0.1.0.md");
    if (v010) {
      if (
        !v010.includes(`workbench schema **${s.workbench_schema}**`) ||
        !v010.includes(`MIN_READER_SCHEMA_VERSION\` **${s.min_reader_schema_version}**`) ||
        !v010.includes(`host contract **${s.host_contract_version}**`)
      ) {
        issues.push(
          `docs/releases/v0.1.0.md: missing current stack compatibility summary (workbench ${s.workbench_schema}, MIN_READER_SCHEMA_VERSION ${s.min_reader_schema_version}, host contract ${s.host_contract_version})`,
        );
      }
    }
  } else if (repoName === "GitPulse") {
    const readme = readIfExists("README.md");
    if (readme) {
      if (gp.published_tag !== gp.target_tag && readme.includes(`/releases/tag/${gp.target_tag}`)) {
        issues.push(
          `README.md: links to unpublished release tag ${gp.target_tag} (latest published tag is ${gp.published_tag})`,
        );
      }
      if (!manvi.go_mod.has_replace_directives) {
        if (/fails for the same `replace` reason/.test(readme)) {
          issues.push(
            `README.md: falsely claims Manvi/manvi/go.mod has replace directives (manvi/go.mod uses pinned pseudo-versions with zero replace directives)`,
          );
        }
      }
      if (dc.go_mod.has_replace_directives && !/go install …@latest` fails here because the module has a `replace` line/.test(readme)) {
        issues.push(
          `README.md: missing required note on DevCouncil's local gusset replace directive in backend/go_orchestrator/go.mod`,
        );
      }
    }
    const inst = readIfExists("docs/INSTALLATION.md");
    if (inst) {
      for (const m of inst.matchAll(/workbench schema (\d+)/g)) {
        if (Number(m[1]) !== s.workbench_schema) {
          issues.push(`docs/INSTALLATION.md: cites workbench schema ${m[1]}, expected ${s.workbench_schema}`);
        }
      }
      if (!inst.includes(`MIN_READER_SCHEMA_VERSION\` ${s.min_reader_schema_version}`)) {
        issues.push(`docs/INSTALLATION.md: missing MIN_READER_SCHEMA_VERSION ${s.min_reader_schema_version}`);
      }
    }
    const lease = readIfExists("contracts/lease.schema.md");
    if (lease) {
      for (const m of lease.matchAll(/WORKBENCH_SCHEMA\s*=\s*(\d+)/g)) {
        if (Number(m[1]) !== s.workbench_schema) {
          issues.push(`contracts/lease.schema.md: cites WORKBENCH_SCHEMA = ${m[1]}, expected ${s.workbench_schema}`);
        }
      }
    }
    const notes = readIfExists("docs/RELEASE_NOTES_v0.2.0.md");
    if (notes) {
      if (gp.published_tag !== gp.target_tag && notes.includes(`/releases/tag/${gp.target_tag}`)) {
        issues.push(
          `docs/RELEASE_NOTES_v0.2.0.md: links to unpublished release tag ${gp.target_tag} (latest published tag is ${gp.published_tag})`,
        );
      }
      if (
        !notes.includes(`workbench schema **${s.workbench_schema}**`) ||
        !notes.includes(`MIN_READER_SCHEMA_VERSION\` **${s.min_reader_schema_version}**`) ||
        !notes.includes(`host contract **${s.host_contract_version}**`)
      ) {
        issues.push(
          `docs/RELEASE_NOTES_v0.2.0.md: missing current stack schema parity summary (workbench ${s.workbench_schema}, MIN_READER_SCHEMA_VERSION ${s.min_reader_schema_version}, host contract ${s.host_contract_version})`,
        );
      }
    }
    const relRs = readIfExists("src-tauri/src/tool_install/release.rs");
    if (relRs) {
      for (const m of relRs.matchAll(/requires at least (\d+)\s*\(`MIN_READER_SCHEMA_VERSION`\)/g)) {
        if (Number(m[1]) !== s.min_reader_schema_version) {
          issues.push(
            `src-tauri/src/tool_install/release.rs: cites MIN_READER_SCHEMA_VERSION ${m[1]}, expected ${s.min_reader_schema_version}`,
          );
        }
      }
      for (const m of relRs.matchAll(/dc-store (\d+) \/ workbench (\d+)/g)) {
        if (Number(m[1]) !== s.dc_store_schema || Number(m[2]) !== s.workbench_schema) {
          issues.push(
            `src-tauri/src/tool_install/release.rs: cites dc-store ${m[1]} / workbench ${m[2]}, expected ${s.dc_store_schema} / ${s.workbench_schema}`,
          );
        }
      }
    }
  } else if (repoName === "Jarvis") {
    const readme = readIfExists("README.md");
    if (readme) {
      const expectedTag = jarvis.published_tag || jarvis.target_tag;
      for (const m of readme.matchAll(/--version\s+(v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)/g)) {
        if (m[1] !== expectedTag) {
          issues.push(`README.md: release command uses --version ${m[1]}, expected ${expectedTag} from stack manifest`);
        }
      }
      if (!manvi.go_mod.has_replace_directives) {
        if (/Manvi's `go\.mod`\s+replaces DevCouncil and gusset/.test(readme)) {
          issues.push(
            `README.md: falsely claims Manvi/manvi/go.mod replaces DevCouncil and gusset with sibling checkouts (manvi/go.mod has zero replace directives)`,
          );
        }
      }
    }
  }

  return issues;
}

/**
 * @param {{ root?: string, manifestRoot?: string, repoName?: string }} [options]
 */
export function renderStackDocsForRoot({
  root = DEFAULT_ROOT,
  manifestRoot = root,
  repoName = detectRepoName(root),
} = {}) {
  const manifest = loadStackManifest(manifestRoot);
  const targets = getTargetsForRepo(repoName, manifest);
  const results = [];
  const missingMarkers = [];

  for (const target of targets) {
    const absPath = path.join(root, target.relPath);
    const original = readUtf8(absPath);
    let updated = original;
    const fileMissing = [];
    for (const [id, body] of target.sections) {
      const res = replaceGeneratedBlock(updated, id, body, target.style);
      if (res.missing) {
        fileMissing.push(`${target.relPath}: missing generated markers for "${id}" (${res.begin})`);
      } else {
        updated = res.updated;
      }
    }
    missingMarkers.push(...fileMissing);
    results.push({
      relPath: target.relPath,
      absPath,
      original,
      updated,
      changed: original !== updated,
      missingMarkers: fileMissing,
    });
  }

  const claimIssues = checkStaleClaims(repoName, root, manifest);
  return { repoName, manifest, results, missingMarkers, claimIssues };
}

/** @param {string[]} argv */
export function runStackDocsCli(argv) {
  let check = false;
  let root = DEFAULT_ROOT;
  let manifestRoot = null;
  let repoName = null;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--check") {
      check = true;
    } else if (arg === "--root") {
      root = path.resolve(argv[++i] ?? "");
    } else if (arg === "--manifest-root") {
      manifestRoot = path.resolve(argv[++i] ?? "");
    } else if (arg === "--repo") {
      repoName = argv[++i] ?? "";
    } else {
      console.error(`stack-docs: unknown argument: ${arg}`);
      return 1;
    }
  }

  const effectiveManifestRoot = manifestRoot ?? root;
  const effectiveRepo = repoName || detectRepoName(root);
  const { results, missingMarkers, claimIssues } = renderStackDocsForRoot({
    root,
    manifestRoot: effectiveManifestRoot,
    repoName: effectiveRepo,
  });

  const drifted = results.filter((r) => r.changed);

  if (check) {
    const problems = [
      ...missingMarkers,
      ...drifted.map((item) => `${item.relPath}: generated block is out of date`),
      ...claimIssues,
    ];
    if (problems.length > 0) {
      console.error(`Stack documentation parity check failed for ${effectiveRepo}:`);
      for (const p of problems) {
        console.error(`  - ${p}`);
      }
      console.error("Run `node scripts/gen-docs.mjs` to regenerate.");
      return 1;
    }
    return 0;
  }

  if (missingMarkers.length > 0) {
    console.error(`Cannot regenerate ${effectiveRepo} docs; missing generated markers:`);
    for (const m of missingMarkers) {
      console.error(`  - ${m}`);
    }
    return 1;
  }

  for (const item of drifted) {
    fs.writeFileSync(item.absPath, item.updated, "utf8");
    console.log(`Updated ${item.relPath}`);
  }
  if (drifted.length === 0) {
    console.log(`All generated stack docs for ${effectiveRepo} are up to date.`);
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(__filename)) {
  try {
    process.exit(runStackDocsCli(process.argv.slice(2)));
  } catch (err) {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
