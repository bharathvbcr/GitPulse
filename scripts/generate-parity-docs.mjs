#!/usr/bin/env node
/**
 * Canonical competitive parity matrix validator and Markdown table generator.
 *
 * Reads `docs/perf-data/parity-matrix.json` and deterministically syncs
 * delimited HTML comment blocks in:
 *   - docs/WHY_WAYLODE.md          (git-clients, agent-workbenches)
 *   - docs/MAVI.md                 (manvi-chat)
 *   - docs/launch/WHALE_FIELD_GUIDE.md (field-guide-summary)
 *
 * Usage:
 *   node scripts/generate-parity-docs.mjs          generate/update Markdown blocks
 *   node scripts/generate-parity-docs.mjs --check  exit 1 if JSON is invalid or any block differs
 *
 * Zero third-party dependencies: uses Node 22 built-ins only and runs completely offline.
 */

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const PARITY_DATA_REL_PATH = "docs/perf-data/parity-matrix.json";

export const VALID_STATUSES = /** @type {const} */ ([
  "verified_yes",
  "partial",
  "verified_no",
  "unverified",
  "na",
]);

export const REQUIRED_GIT_CLIENT_IDS = /** @type {const} */ ([
  "tower",
  "fork",
  "sublime-merge",
  "gitkraken-desktop",
  "github-desktop",
  "lazygit",
]);

export const REQUIRED_AGENT_WORKBENCH_IDS = /** @type {const} */ ([
  "claude-code",
  "codex-app",
  "cursor",
  "t3-code",
  "conductor",
  "vibe-kanban",
  "orca",
]);

export const REQUIRED_COMPETITOR_IDS = /** @type {const} */ ([
  ...REQUIRED_GIT_CLIENT_IDS,
  ...REQUIRED_AGENT_WORKBENCH_IDS,
]);

export const REQUIRED_CHAT_COMPETITOR_IDS = /** @type {const} */ ([
  "waylode",
  "t3-code",
  "orca",
]);

export const REQUIRED_GIT_WORKBENCH_DIMENSION_IDS = /** @type {const} */ ([
  "staging",
  "hunk_line_editing",
  "interactive_rebase",
  "stash",
  "submodules_lfs",
  "blame",
  "history_search",
  "undo",
  "commit_signing",
  "keyboard_coverage",
  "accessibility",
  "startup_memory_footprint",
  "large_repo_graph_speed",
  "parallel_worktree_agents",
  "collision_a2a_coordination",
  "code_graph_impact",
  "policy_load_task_gates",
]);

export const REQUIRED_MANVI_CHAT_DIMENSION_IDS = /** @type {const} */ ([
  "chat_structured_timeline",
  "chat_inline_approvals",
  "chat_ask_user_question",
  "chat_live_per_turn_diffs",
  "chat_subagent_isolation",
  "chat_message_queue_drafts",
  "chat_transcript_resume",
  "chat_terminal_handoff",
  "chat_child_terminal_cards",
  "chat_ssh_remote_execution",
  "chat_multi_provider_backends",
  "chat_worktree_isolation",
  "chat_policy_guard_redaction",
  "chat_attachments_turn_restore",
]);

export const REQUIRED_DIMENSION_IDS = /** @type {const} */ ([
  ...REQUIRED_GIT_WORKBENCH_DIMENSION_IDS,
  ...REQUIRED_MANVI_CHAT_DIMENSION_IDS,
]);

const ISO_DATE_RE = /^\d{4}-\d{2}-\d{2}$/;
const COMMIT_SHA_RE = /^[0-9a-f]{7,40}$/;
const HTTPS_URL_RE = /^https:\/\/\S+$/;
const TMP_OR_SCRATCH_RE = /(?:\/(?:private\/)?tmp\/|\/var\/folders\/|\bscratch\/)/i;

/**
 * Map a cell status to its display glyph.
 * Preserves contracts/README.md:L54-L55: unverified and any unrecognized status
 * MUST degrade to `?` and never render as `✅` or `❌`.
 *
 * @param {string} status
 * @returns {string}
 */
export function renderStatusGlyph(status) {
  switch (status) {
    case "verified_yes":
      return "✅";
    case "partial":
      return "◐";
    case "verified_no":
      return "❌";
    case "na":
      return "n/a";
    case "unverified":
    default:
      return "?";
  }
}

/**
 * Escape Markdown table cell text so pipes and newlines cannot break table layout.
 * @param {string} text
 * @returns {string}
 */
function escapeCell(text) {
  return String(text).replace(/\|/g, "\\|").replace(/\r?\n/g, " ").trim();
}

/**
 * Format a single parity cell for Markdown rendering.
 * Every non-unverified cell displays its verification date linked to its official source URL.
 * Unverified (or unrecognized) cells render with `?` and never as `✅` or `❌`.
 *
 * @param {any} cell
 * @returns {string}
 */
export function formatParityCell(cell) {
  if (!cell || typeof cell !== "object") return "?";
  const glyph = renderStatusGlyph(cell.status);
  const note = cell.note ? escapeCell(cell.note) : "";
  if (glyph === "?") {
    return note ? `? ${note}` : "?";
  }
  const sourcePart =
    cell.source_url && cell.verified_date
      ? ` ([${cell.verified_date}](${cell.source_url}))`
      : cell.verified_date
        ? ` (${cell.verified_date})`
        : "";
  const benchPart = cell.benchmark_ref ? ` · \`${escapeCell(cell.benchmark_ref)}\`` : "";
  return `${glyph}${note ? ` ${note}` : ""}${benchPart}${sourcePart}`;
}

/**
 * Validate `docs/perf-data/parity-matrix.json` structure, required coverage,
 * source/date provenance, benchmark backing, scratch-path hygiene, and commit staleness.
 *
 * @param {any} matrix
 * @param {{ repoRoot?: string, checkStaleness?: boolean }} [options]
 * @returns {{ valid: boolean, errors: string[] }}
 */
export function validateParityMatrix(matrix, options = {}) {
  const { repoRoot = REPO_ROOT, checkStaleness = true } = options;
  /** @type {string[]} */
  const errors = [];

  if (!matrix || typeof matrix !== "object" || Array.isArray(matrix)) {
    return { valid: false, errors: ["parity-matrix.json root must be a JSON object"] };
  }

  if (matrix.schema_version !== 1) {
    errors.push(`schema_version must be 1 (got ${JSON.stringify(matrix.schema_version)})`);
  }
  if (typeof matrix.waylode_commit !== "string" || !COMMIT_SHA_RE.test(matrix.waylode_commit)) {
    errors.push(`waylode_commit must be a 7-40 char lowercase hex SHA (got ${JSON.stringify(matrix.waylode_commit)})`);
  }
  if (typeof matrix.verified_date !== "string" || !ISO_DATE_RE.test(matrix.verified_date)) {
    errors.push(`verified_date must be ISO YYYY-MM-DD (got ${JSON.stringify(matrix.verified_date)})`);
  }
  if (
    typeof matrix.max_staleness_commits !== "number" ||
    !Number.isInteger(matrix.max_staleness_commits) ||
    matrix.max_staleness_commits <= 0
  ) {
    errors.push(
      `max_staleness_commits must be a positive integer (got ${JSON.stringify(matrix.max_staleness_commits)})`,
    );
  }

  const serialized = JSON.stringify(matrix);
  const scratchMatch = TMP_OR_SCRATCH_RE.exec(serialized);
  if (scratchMatch) {
    errors.push(`parity-matrix.json must not reference /tmp/ or scratch paths (found ${JSON.stringify(scratchMatch[0])})`);
  }

  // Validate competitors
  if (!Array.isArray(matrix.competitors)) {
    errors.push("competitors must be an array");
  } else {
    const byId = new Map();
    for (const comp of matrix.competitors) {
      if (!comp || typeof comp !== "object") {
        errors.push("competitors entry must be an object");
        continue;
      }
      if (typeof comp.id !== "string" || !comp.id) {
        errors.push("competitor entry missing string id");
        continue;
      }
      if (byId.has(comp.id)) {
        errors.push(`duplicate competitor id: ${comp.id}`);
      }
      byId.set(comp.id, comp);
      if (typeof comp.name !== "string" || !comp.name) {
        errors.push(`competitor ${comp.id} missing name`);
      }
      if (!["baseline", "git_clients", "agent_workbenches"].includes(comp.group)) {
        errors.push(`competitor ${comp.id} has invalid group ${JSON.stringify(comp.group)}`);
      }
      if (typeof comp.official_url !== "string" || !HTTPS_URL_RE.test(comp.official_url)) {
        errors.push(`competitor ${comp.id} must have an https:// official_url`);
      }
    }

    if (!byId.has("waylode") || byId.get("waylode").group !== "baseline") {
      errors.push("missing required baseline competitor: waylode");
    }
    for (const id of REQUIRED_GIT_CLIENT_IDS) {
      if (!byId.has(id)) errors.push(`missing required Git client competitor: ${id}`);
      else if (byId.get(id).group !== "git_clients") {
        errors.push(`competitor ${id} must be in group "git_clients"`);
      }
    }
    for (const id of REQUIRED_AGENT_WORKBENCH_IDS) {
      if (!byId.has(id)) errors.push(`missing required agent workbench competitor: ${id}`);
      else if (byId.get(id).group !== "agent_workbenches") {
        errors.push(`competitor ${id} must be in group "agent_workbenches"`);
      }
    }
  }

  // Validate dimensions & cells
  if (!Array.isArray(matrix.dimensions)) {
    errors.push("dimensions must be an array");
  } else {
    const dimById = new Map();
    for (const dim of matrix.dimensions) {
      if (!dim || typeof dim !== "object") {
        errors.push("dimension entry must be an object");
        continue;
      }
      if (typeof dim.id !== "string" || !dim.id) {
        errors.push("dimension entry missing string id");
        continue;
      }
      if (dimById.has(dim.id)) {
        errors.push(`duplicate dimension id: ${dim.id}`);
      }
      dimById.set(dim.id, dim);

      if (typeof dim.name !== "string" || !dim.name) {
        errors.push(`dimension ${dim.id} missing name`);
      }
      if (!["git_workbench", "manvi_chat"].includes(dim.section)) {
        errors.push(`dimension ${dim.id} has invalid section ${JSON.stringify(dim.section)}`);
      }
      if (!dim.cells || typeof dim.cells !== "object" || Array.isArray(dim.cells)) {
        errors.push(`dimension ${dim.id} missing cells object`);
        continue;
      }

      const expectedCompIds =
        dim.section === "git_workbench"
          ? ["waylode", ...REQUIRED_COMPETITOR_IDS]
          : [...REQUIRED_CHAT_COMPETITOR_IDS];

      for (const compId of expectedCompIds) {
        const cell = dim.cells[compId];
        if (!cell || typeof cell !== "object") {
          errors.push(`dimension ${dim.id} missing cell for competitor ${compId}`);
          continue;
        }
        if (!VALID_STATUSES.includes(cell.status)) {
          errors.push(`cell ${dim.id}.${compId} has invalid status ${JSON.stringify(cell.status)}`);
        }
        if (typeof cell.note !== "string" || cell.note.trim() === "") {
          errors.push(`cell ${dim.id}.${compId} must have a non-empty note`);
        }

        if (cell.status !== "unverified") {
          if (typeof cell.source_url !== "string" || !HTTPS_URL_RE.test(cell.source_url)) {
            errors.push(`claimed cell ${dim.id}.${compId} (status=${cell.status}) must have an https:// source_url`);
          }
          if (typeof cell.verified_date !== "string" || !ISO_DATE_RE.test(cell.verified_date)) {
            errors.push(`claimed cell ${dim.id}.${compId} (status=${cell.status}) must have an ISO YYYY-MM-DD verified_date`);
          }
          if (dim.requires_benchmark) {
            if (
              typeof cell.benchmark_ref !== "string" ||
              (!cell.benchmark_ref.startsWith("docs/PERFORMANCE.md") &&
                !cell.benchmark_ref.startsWith("docs/perf-data/"))
            ) {
              errors.push(
                `benchmark cell ${dim.id}.${compId} cannot be claimed (${cell.status}) without a committed benchmark_ref in docs/PERFORMANCE.md or docs/perf-data/`,
              );
            } else if (repoRoot) {
              const refPath = cell.benchmark_ref.split("#")[0];
              if (!existsSync(path.join(repoRoot, refPath))) {
                errors.push(`benchmark_ref target does not exist: ${refPath} (in ${dim.id}.${compId})`);
              }
            }
          }
        }
      }
    }

    for (const id of REQUIRED_GIT_WORKBENCH_DIMENSION_IDS) {
      if (!dimById.has(id)) errors.push(`missing required Git/workbench dimension: ${id}`);
      else if (dimById.get(id).section !== "git_workbench") {
        errors.push(`dimension ${id} must belong to section "git_workbench"`);
      }
    }
    for (const id of REQUIRED_MANVI_CHAT_DIMENSION_IDS) {
      if (!dimById.has(id)) errors.push(`missing required Manvi chat dimension: ${id}`);
      else if (dimById.get(id).section !== "manvi_chat") {
        errors.push(`dimension ${id} must belong to section "manvi_chat"`);
      }
    }
  }

  // Staleness check against local git HEAD (skipped gracefully on shallow clones where commit isn't present)
  if (
    checkStaleness &&
    repoRoot &&
    typeof matrix.waylode_commit === "string" &&
    COMMIT_SHA_RE.test(matrix.waylode_commit) &&
    typeof matrix.max_staleness_commits === "number" &&
    matrix.max_staleness_commits > 0 &&
    existsSync(path.join(repoRoot, ".git"))
  ) {
    try {
      const isShallow =
        execFileSync("git", ["rev-parse", "--is-shallow-repository"], {
          cwd: repoRoot,
          encoding: "utf8",
          timeout: 5_000,
        }).trim() === "true";

      let isAncestor = false;
      try {
        execFileSync("git", ["merge-base", "--is-ancestor", matrix.waylode_commit, "HEAD"], {
          cwd: repoRoot,
          stdio: "ignore",
          timeout: 5_000,
        });
        isAncestor = true;
      } catch {
        isAncestor = false;
      }

      if (isAncestor) {
        const behind = Number(
          execFileSync("git", ["rev-list", "--count", `${matrix.waylode_commit}..HEAD`], {
            cwd: repoRoot,
            encoding: "utf8",
            timeout: 5_000,
          }).trim(),
        );
        if (Number.isFinite(behind) && behind > matrix.max_staleness_commits) {
          errors.push(
            `waylode_commit ${matrix.waylode_commit} is ${behind} commits behind HEAD (max_staleness_commits=${matrix.max_staleness_commits})`,
          );
        }
      } else if (!isShallow) {
        errors.push(`waylode_commit ${matrix.waylode_commit} is not an ancestor of HEAD`);
      }
    } catch {
      // Git unavailable or not a git worktree; skip staleness check.
    }
  }

  return { valid: errors.length === 0, errors };
}

/**
 * Render a Markdown comparison table + deduplicated Sources list for a set of
 * dimensions and competitors.
 *
 * @param {any} matrix
 * @param {any[]} dimensions
 * @param {any[]} competitors
 * @param {{ dataLink: string }} opts
 * @returns {string}
 */
function renderMatrixSection(matrix, dimensions, competitors, { dataLink }) {
  const headerCols = [
    "Dimension",
    ...competitors.map((c) =>
      c.id === "waylode" ? `**${c.name}** (\`${matrix.waylode_commit}\`)` : `[${c.name}](${c.official_url})`,
    ),
  ];
  const sepCols = headerCols.map(() => "---");

  const lines = [
    `_Generated from [\`docs/perf-data/parity-matrix.json\`](${dataLink}) · verified \`${matrix.verified_date}\` against Waylode \`${matrix.waylode_commit}\`. Legend: ✅ verified yes · ◐ partial · ❌ verified no · **?** unverified (never rendered as ✅ or ❌) · n/a._`,
    "",
    `| ${headerCols.join(" | ")} |`,
    `| ${sepCols.join(" | ")} |`,
  ];

  /** @type {Map<string, Set<string>>} */
  const sourcesByComp = new Map();
  for (const c of competitors) {
    sourcesByComp.set(c.id, new Set([c.official_url]));
  }

  for (const dim of dimensions) {
    const row = [`**${escapeCell(dim.name)}**`];
    for (const comp of competitors) {
      const cell = dim.cells[comp.id];
      row.push(formatParityCell(cell));
      if (cell && typeof cell.source_url === "string" && HTTPS_URL_RE.test(cell.source_url)) {
        sourcesByComp.get(comp.id)?.add(cell.source_url);
      }
    }
    lines.push(`| ${row.join(" | ")} |`);
  }

  lines.push("", "**Sources (official documentation and repositories):**", "");
  for (const comp of competitors) {
    const urls = [...(sourcesByComp.get(comp.id) ?? [])];
    const links = urls.map((u) => {
      const label = u.replace(/^https?:\/\//, "").replace(/\/$/, "");
      return `[${label}](${u})`;
    });
    lines.push(`- **${comp.name}:** ${links.join(" · ")}`);
  }

  return lines.join("\n");
}

/**
 * Render all generated Markdown blocks keyed by file path and marker name.
 *
 * @param {any} matrix
 * @returns {Record<string, Record<string, string>>}
 */
export function renderDocBlocks(matrix) {
  const byId = new Map(matrix.competitors.map((/** @type {any} */ c) => [c.id, c]));
  const waylode = byId.get("waylode");
  const gitClients = [waylode, ...REQUIRED_GIT_CLIENT_IDS.map((id) => byId.get(id))];
  const agentWorkbenches = [waylode, ...REQUIRED_AGENT_WORKBENCH_IDS.map((id) => byId.get(id))];
  const chatCompetitors = REQUIRED_CHAT_COMPETITOR_IDS.map((id) => byId.get(id));

  const gitWorkbenchDims = matrix.dimensions.filter((/** @type {any} */ d) => d.section === "git_workbench");
  const manviChatDims = matrix.dimensions.filter((/** @type {any} */ d) => d.section === "manvi_chat");

  const fieldGuideSummary = [
    `### Git clients parity (17 dimensions, verified \`${matrix.verified_date}\`)`,
    "",
    renderMatrixSection(matrix, gitWorkbenchDims, gitClients, {
      dataLink: "../perf-data/parity-matrix.json",
    }),
    "",
    `### Agent workbenches parity (17 dimensions, verified \`${matrix.verified_date}\`)`,
    "",
    renderMatrixSection(matrix, gitWorkbenchDims, agentWorkbenches, {
      dataLink: "../perf-data/parity-matrix.json",
    }),
    "",
    `### Manvi & Mavi chat parity: Waylode vs. T3 Code and Orca (14 dimensions, verified \`${matrix.verified_date}\`)`,
    "",
    renderMatrixSection(matrix, manviChatDims, chatCompetitors, {
      dataLink: "../perf-data/parity-matrix.json",
    }),
  ].join("\n");

  return {
    "docs/WHY_WAYLODE.md": {
      "parity-matrix:git-clients": renderMatrixSection(matrix, gitWorkbenchDims, gitClients, {
        dataLink: "perf-data/parity-matrix.json",
      }),
      "parity-matrix:agent-workbenches": renderMatrixSection(matrix, gitWorkbenchDims, agentWorkbenches, {
        dataLink: "perf-data/parity-matrix.json",
      }),
    },
    "docs/MAVI.md": {
      "parity-matrix:manvi-chat": renderMatrixSection(matrix, manviChatDims, chatCompetitors, {
        dataLink: "perf-data/parity-matrix.json",
      }),
    },
    "docs/launch/WHALE_FIELD_GUIDE.md": {
      "parity-matrix:field-guide-summary": fieldGuideSummary,
    },
  };
}

/**
 * Replace a single HTML-comment delimited block in `content`.
 *
 * @param {string} content
 * @param {string} marker
 * @param {string} rendered
 * @returns {{ content: string, found: boolean }}
 */
export function replaceDelimitedBlock(content, marker, rendered) {
  const startTag = `<!-- ${marker}:start -->`;
  const endTag = `<!-- ${marker}:end -->`;
  const startIdx = content.indexOf(startTag);
  const endIdx = content.indexOf(endTag);
  if (startIdx === -1 || endIdx === -1 || endIdx < startIdx) {
    return { content, found: false };
  }
  const before = content.slice(0, startIdx + startTag.length);
  const after = content.slice(endIdx);
  return {
    content: `${before}\n${rendered}\n${after}`,
    found: true,
  };
}

/**
 * Validate `docs/perf-data/parity-matrix.json` and sync or check all target Markdown files.
 *
 * @param {{ repoRoot?: string, checkOnly?: boolean, checkStaleness?: boolean }} [options]
 * @returns {{ ok: boolean, errors: string[], staleFiles: string[], updatedFiles: string[] }}
 */
export function syncParityDocs(options = {}) {
  const { repoRoot = REPO_ROOT, checkOnly = false, checkStaleness = true } = options;
  const dataPath = path.join(repoRoot, PARITY_DATA_REL_PATH);
  if (!existsSync(dataPath)) {
    return {
      ok: false,
      errors: [`missing canonical parity matrix: ${PARITY_DATA_REL_PATH}`],
      staleFiles: [],
      updatedFiles: [],
    };
  }

  let matrix;
  try {
    matrix = JSON.parse(readFileSync(dataPath, "utf8"));
  } catch (err) {
    return {
      ok: false,
      errors: [`invalid JSON in ${PARITY_DATA_REL_PATH}: ${err instanceof Error ? err.message : String(err)}`],
      staleFiles: [],
      updatedFiles: [],
    };
  }

  const validation = validateParityMatrix(matrix, { repoRoot, checkStaleness });
  if (!validation.valid) {
    return { ok: false, errors: validation.errors, staleFiles: [], updatedFiles: [] };
  }

  const blocksByFile = renderDocBlocks(matrix);
  /** @type {string[]} */
  const errors = [];
  /** @type {string[]} */
  const staleFiles = [];
  /** @type {string[]} */
  const updatedFiles = [];

  for (const [relPath, blocks] of Object.entries(blocksByFile)) {
    const absPath = path.join(repoRoot, relPath);
    if (!existsSync(absPath)) {
      errors.push(`target Markdown file does not exist: ${relPath}`);
      continue;
    }
    const original = readFileSync(absPath, "utf8");
    let next = original;
    for (const [marker, rendered] of Object.entries(blocks)) {
      const replaced = replaceDelimitedBlock(next, marker, rendered);
      if (!replaced.found) {
        errors.push(`missing HTML comment markers <!-- ${marker}:start --> / <!-- ${marker}:end --> in ${relPath}`);
        continue;
      }
      next = replaced.content;
    }
    if (next !== original) {
      if (checkOnly) {
        staleFiles.push(relPath);
      } else {
        writeFileSync(absPath, next, "utf8");
        updatedFiles.push(relPath);
      }
    }
  }

  return {
    ok: errors.length === 0 && staleFiles.length === 0,
    errors,
    staleFiles,
    updatedFiles,
  };
}

/**
 * CLI entrypoint.
 * @param {string[]} argv
 * @returns {number}
 */
export function main(argv = process.argv.slice(2)) {
  if (argv.includes("--help") || argv.includes("-h")) {
    console.log("Usage: node scripts/generate-parity-docs.mjs [--check]");
    return 0;
  }
  const checkOnly = argv.includes("--check");
  const unknown = argv.filter((arg) => arg !== "--check");
  if (unknown.length > 0) {
    console.error(`Unknown argument(s): ${unknown.join(", ")}`);
    return 2;
  }

  const result = syncParityDocs({ checkOnly });
  if (result.errors.length > 0) {
    console.error("Parity matrix validation failed:");
    for (const err of result.errors) console.error(`  - ${err}`);
    return 1;
  }
  if (checkOnly && result.staleFiles.length > 0) {
    console.error("Parity matrix Markdown blocks are out of sync with docs/perf-data/parity-matrix.json:");
    for (const file of result.staleFiles) console.error(`  - ${file}`);
    console.error("Run `bun run generate:parity-docs` to regenerate.");
    return 1;
  }
  if (checkOnly) {
    console.log("Parity matrix JSON and generated Markdown tables are valid and in sync.");
  } else if (result.updatedFiles.length > 0) {
    console.log(`Updated parity Markdown blocks in: ${result.updatedFiles.join(", ")}`);
  } else {
    console.log("Parity Markdown blocks are already up to date.");
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
