#!/usr/bin/env node
/**
 * Deterministic reference documentation generator for Waylode / GitPulse.
 *
 * Parses committed source files and JSON snapshots directly (without compiling
 * Rust binaries) and generates:
 *   - docs/reference/MCP_TOOLS.md
 *   - docs/reference/CLI_AND_BINARIES.md
 *   - docs/reference/PROTOCOLS.md
 *
 * Usage:
 *   node scripts/generate-reference-docs.mjs [--write]   generate/update docs
 *   node scripts/generate-reference-docs.mjs --check     exit 1 if any file drifted
 */

import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const DEFAULT_REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** Plain code-point sort comparator (locale-independent across OSes). */
export function compareCodePoints(a, b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Normalize line endings to LF and ensure a single trailing newline. */
export function normalizeLf(text) {
  return `${text.replace(/\r\n/g, "\n").replace(/\r/g, "\n").replace(/\n*$/, "")}\n`;
}

/** Convert a filesystem path to repo-relative POSIX forward slashes. */
function toPosixRelative(repoRoot, absPath) {
  return path.relative(repoRoot, absPath).split(path.sep).join("/");
}

/** Escape pipe characters and newlines for Markdown table cells. */
function mdCell(text) {
  return String(text ?? "")
    .replace(/\r?\n+/g, " ")
    .replace(/\|/g, "\\|")
    .trim();
}

/** Convert PascalCase Rust enum variant to kebab-case CLI subcommand name. */
export function pascalToKebab(name) {
  return name
    .replace(/([a-z0-9])([A-Z])/g, "$1-$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1-$2")
    .toLowerCase();
}

/** Read a UTF-8 file with LF normalization. */
function readUtf8(filePath) {
  return readFileSync(filePath, "utf8").replace(/\r\n/g, "\n");
}

/**
 * Strip `#[cfg(test)] mod ... { ... }` test modules from Rust source so test
 * fixtures are never mistaken for production protocol constants, while keeping
 * top-level `pub const` declarations intact even when earlier functions have
 * inline `#[cfg(test)]` lines.
 */
function stripCfgTest(rustSource) {
  const re = /^[ \t]*#\[cfg\(test\)\]\s+mod\s+\w+\s*\{/gm;
  const match = re.exec(rustSource);
  return match ? rustSource.slice(0, match.index) : rustSource;
}

/* ── 1. MCP Tools Reference ──────────────────────────────────────────────── */

const MCP_CATEGORY_ORDER = [
  "DevMap & Code Intelligence",
  "Repository Intelligence, Git & Ledger",
  "Worktrees, Branches, Stacks & PRs",
  "Sessions, Claims & Multi-Agent Coordination",
  "Tasks, Proposals, Campaigns & Checkpoints",
  "Terminals, Commands & Builds",
  "Team & Sync",
  "Host, Runtime & Utilities",
];

/** Deterministically assign an MCP tool name to a documentation category. */
export function categorizeMcpTool(toolName) {
  if (toolName.startsWith("devmap_") || toolName.startsWith("waylode_codeintel_")) {
    return "DevMap & Code Intelligence";
  }
  if (
    toolName.startsWith("waylode_worktree_") ||
    toolName.startsWith("waylode_branch_") ||
    toolName.startsWith("waylode_pr_") ||
    toolName.startsWith("waylode_stack_") ||
    toolName === "waylode_merge_conflicts"
  ) {
    return "Worktrees, Branches, Stacks & PRs";
  }
  if (
    toolName.startsWith("waylode_team_") ||
    toolName.startsWith("waylode_sync_")
  ) {
    return "Team & Sync";
  }
  if (
    toolName.startsWith("waylode_task_") ||
    toolName.endsWith("_task") ||
    toolName.endsWith("_tasks") ||
    toolName.startsWith("waylode_propose_") ||
    toolName.startsWith("waylode_proposal_") ||
    toolName === "waylode_land_proposals" ||
    toolName.startsWith("waylode_campaign_") ||
    toolName.startsWith("waylode_checkpoint_") ||
    toolName === "waylode_turn_checkpoints"
  ) {
    return "Tasks, Proposals, Campaigns & Checkpoints";
  }
  if (
    toolName.startsWith("waylode_terminal_") ||
    toolName.startsWith("waylode_pty_") ||
    toolName.startsWith("waylode_shell_") ||
    toolName.startsWith("waylode_build_") ||
    toolName.startsWith("waylode_command_") ||
    toolName.startsWith("waylode_exec") ||
    toolName.startsWith("waylode_run_")
  ) {
    return "Terminals, Commands & Builds";
  }
  if (
    toolName.startsWith("waylode_session") ||
    toolName.startsWith("waylode_agent_") ||
    toolName === "waylode_kickoff_agent" ||
    toolName.startsWith("waylode_peer_") ||
    toolName.startsWith("waylode_message_") ||
    toolName.startsWith("waylode_inbox_") ||
    toolName.startsWith("waylode_claim_") ||
    toolName.startsWith("waylode_handoff") ||
    toolName === "waylode_open_repos"
  ) {
    return "Sessions, Claims & Multi-Agent Coordination";
  }
  if (
    toolName.startsWith("waylode_ledger_") ||
    toolName.startsWith("waylode_insights") ||
    toolName.startsWith("waylode_collision") ||
    toolName.startsWith("waylode_status") ||
    toolName.startsWith("waylode_changes") ||
    toolName === "waylode_active_changes" ||
    toolName === "waylode_change_context" ||
    toolName === "waylode_provenance" ||
    toolName.startsWith("waylode_context") ||
    toolName.startsWith("waylode_landed") ||
    toolName.startsWith("waylode_diff") ||
    toolName.startsWith("waylode_git_") ||
    toolName.startsWith("waylode_repo_") ||
    toolName.startsWith("waylode_file_") ||
    toolName.startsWith("waylode_features")
  ) {
    return "Repository Intelligence, Git & Ledger";
  }
  return "Host, Runtime & Utilities";
}

function summarizeParamType(propSchema) {
  if (!propSchema || typeof propSchema !== "object") return "any";
  if (Array.isArray(propSchema.enum) && propSchema.enum.length > 0) {
    const base = propSchema.type || "enum";
    return `${base}(${propSchema.enum.map((v) => JSON.stringify(v)).join("\\|")})`;
  }
  if (propSchema.type === "array") {
    const itemType = propSchema.items?.type || "any";
    return `${itemType}[]`;
  }
  if (Array.isArray(propSchema.type)) {
    return propSchema.type.join("\\|");
  }
  return propSchema.type || "any";
}

function slugifyHeading(title) {
  return title
    .toLowerCase()
    .replace(/[^a-z0-9\s-]/g, "")
    .trim()
    .replace(/\s+/g, "-");
}

export function generateMcpToolsDoc(repoRoot) {
  const snapshotRel = "src-tauri/src/mcp/tool_input_schemas.snapshot.json";
  const snapshotPath = path.join(repoRoot, snapshotRel);
  const snapshot = JSON.parse(readUtf8(snapshotPath));
  const toolNames = Object.keys(snapshot).sort(compareCodePoints);

  const waylodeCount = toolNames.filter((n) => n.startsWith("waylode_")).length;
  const devmapCount = toolNames.filter((n) => n.startsWith("devmap_")).length;

  /** @type {Map<string, string[]>} */
  const byCategory = new Map();
  for (const cat of MCP_CATEGORY_ORDER) byCategory.set(cat, []);
  for (const name of toolNames) {
    const cat = categorizeMcpTool(name);
    if (!byCategory.has(cat)) byCategory.set(cat, []);
    byCategory.get(cat).push(name);
  }

  const lines = [
    "<!-- AUTO-GENERATED FILE. DO NOT EDIT DIRECTLY. -->",
    `<!-- Source: ${snapshotRel} via scripts/generate-reference-docs.mjs -->`,
    "<!-- Regenerate with: bun run docs:generate -->",
    "",
    "# MCP Tools Reference",
    "",
    `Canonical inventory of **${toolNames.length} MCP tools** (**${waylodeCount}** \`waylode_*\` and **${devmapCount}** \`devmap_*\`) generated directly from \`${snapshotRel}\`.`,
    "",
    "## Summary",
    "",
    "| Namespace | Count |",
    "| --- | ---: |",
    `| \`waylode_*\` | ${waylodeCount} |`,
    `| \`devmap_*\` | ${devmapCount} |`,
    `| **Total** | **${toolNames.length}** |`,
    "",
    "## Categories",
    "",
    "| Category | Tools |",
    "| --- | ---: |",
  ];

  for (const cat of MCP_CATEGORY_ORDER) {
    const tools = byCategory.get(cat) ?? [];
    if (tools.length === 0) continue;
    lines.push(`| [${cat}](#${slugifyHeading(cat)}) | ${tools.length} |`);
  }

  for (const cat of MCP_CATEGORY_ORDER) {
    const tools = byCategory.get(cat) ?? [];
    if (tools.length === 0) continue;
    lines.push("", `## ${cat}`, "");
    lines.push("| Tool | Required Parameters | Optional Parameters | Schema Constraints |");
    lines.push("| --- | --- | --- | --- |");

    for (const name of tools) {
      const schema = snapshot[name] ?? {};
      const props = schema.properties ?? {};
      const requiredSet = new Set(Array.isArray(schema.required) ? schema.required : []);
      const propNames = Object.keys(props).sort(compareCodePoints);

      const reqList = propNames
        .filter((p) => requiredSet.has(p))
        .map((p) => `\`${p}\`: ${summarizeParamType(props[p])}`);
      const optList = propNames
        .filter((p) => !requiredSet.has(p))
        .map((p) => `\`${p}\`: ${summarizeParamType(props[p])}`);

      const constraints = [];
      if (schema.additionalProperties === false) constraints.push("strict object");
      if (propNames.length === 0) constraints.push("no parameters");
      const bounded = propNames.filter(
        (p) =>
          props[p]?.maximum !== undefined ||
          props[p]?.maxItems !== undefined ||
          props[p]?.maxLength !== undefined,
      );
      if (bounded.length > 0) {
        constraints.push(`bounded: ${bounded.map((p) => `\`${p}\``).join(", ")}`);
      }

      lines.push(
        `| \`${mdCell(name)}\` | ${reqList.length ? reqList.join(", ") : "—"} | ${optList.length ? optList.join(", ") : "—"} | ${constraints.length ? constraints.join("; ") : "—"} |`,
      );
    }
  }

  return normalizeLf(lines.join("\n"));
}

/* ── 2. CLI & Binaries Reference ─────────────────────────────────────────── */

/** Parse `[package]` and `[[bin]]` blocks from a Cargo.toml file. */
export function parseCargoManifest(tomlText, relPath) {
  const pkgMatch = tomlText.match(/\[package\]([\s\S]*?)(?=\n\[|\s*$)/);
  const pkgBlock = pkgMatch ? pkgMatch[1] : "";
  const pkgName = pkgBlock.match(/^\s*name\s*=\s*"([^"]+)"/m)?.[1] ?? path.basename(path.dirname(relPath));
  const pkgDesc = pkgBlock.match(/^\s*description\s*=\s*"([^"]+)"/m)?.[1] ?? "";
  const hasLib = /^\[lib\]/m.test(tomlText) || existsSync(path.join(path.dirname(relPath), "src/lib.rs"));

  const bins = [];
  const binRegex = /\[\[bin\]\]([\s\S]*?)(?=\n\[|\s*$)/g;
  let m;
  while ((m = binRegex.exec(tomlText)) !== null) {
    const block = m[1];
    const name = block.match(/^\s*name\s*=\s*"([^"]+)"/m)?.[1];
    const binPath = block.match(/^\s*path\s*=\s*"([^"]+)"/m)?.[1] ?? `src/bin/${name}.rs`;
    const reqFeaturesRaw = block.match(/^\s*required-features\s*=\s*\[([^\]]*)\]/m)?.[1] ?? "";
    const reqFeatures = [...reqFeaturesRaw.matchAll(/"([^"]+)"/g)].map((x) => x[1]);
    if (name) {
      bins.push({
        name,
        packageName: pkgName,
        manifest: relPath,
        sourcePath: `${path.posix.dirname(relPath)}/${binPath}`.replace(/^\.\//, ""),
        requiredFeatures: reqFeatures,
        description: pkgDesc,
      });
    }
  }

  return { packageName: pkgName, description: pkgDesc, manifest: relPath, hasLib, bins };
}

function collectCargoManifests(repoRoot) {
  const candidates = ["src-tauri/Cargo.toml"];
  for (const dirRel of ["crates", "src-tauri/crates"]) {
    const absDir = path.join(repoRoot, dirRel);
    if (!existsSync(absDir)) continue;
    const entries = readdirSync(absDir).sort(compareCodePoints);
    for (const entry of entries) {
      const cargoAbs = path.join(absDir, entry, "Cargo.toml");
      if (existsSync(cargoAbs)) {
        candidates.push(`${dirRel}/${entry}/Cargo.toml`);
      }
    }
  }

  return candidates.map((relPath) => {
    const absPath = path.join(repoRoot, relPath);
    const parsed = parseCargoManifest(readUtf8(absPath), relPath);
    // Check lib.rs existence against repoRoot accurately
    const libRs = path.join(repoRoot, path.dirname(relPath), "src", "lib.rs");
    parsed.hasLib = parsed.hasLib || existsSync(libRs);
    // If a crate has src/main.rs and no explicit [[bin]], record its default bin
    const mainRs = path.join(repoRoot, path.dirname(relPath), "src", "main.rs");
    if (parsed.bins.length === 0 && existsSync(mainRs)) {
      parsed.bins.push({
        name: parsed.packageName,
        packageName: parsed.packageName,
        manifest: relPath,
        sourcePath: `${path.posix.dirname(relPath)}/src/main.rs`,
        requiredFeatures: [],
        description: parsed.description,
      });
    }
    return parsed;
  });
}

/** Extract Rust raw or escaped string literal assigned to `const <NAME>: &str = ...;`. */
function extractRustConstString(rustSource, constName) {
  const startRe = new RegExp(`(?:pub\\s+)?const\\s+${constName}\\s*:\\s*&str\\s*=\\s*"`);
  const m = startRe.exec(rustSource);
  if (!m) return "";
  let i = m.index + m[0].length;
  let out = "";
  while (i < rustSource.length) {
    const ch = rustSource[i];
    if (ch === "\\") {
      const next = rustSource[i + 1];
      if (next === "\n") {
        // Rust string line continuation: skip backslash, newline, and leading spaces
        i += 2;
        while (i < rustSource.length && (rustSource[i] === " " || rustSource[i] === "\t")) i++;
        continue;
      }
      if (next === "n") { out += "\n"; i += 2; continue; }
      if (next === "t") { out += "\t"; i += 2; continue; }
      if (next === '"') { out += '"'; i += 2; continue; }
      if (next === "\\") { out += "\\"; i += 2; continue; }
      out += next ?? "";
      i += 2;
      continue;
    }
    if (ch === '"') break;
    out += ch;
    i++;
  }
  return out;
}

/** Parse `enum Subcommand` variants and `const USAGE` descriptions from `waylode-worktree/src/main.rs`. */
export function parseWorktreeCli(rustSource) {
  const enumStart = rustSource.indexOf("enum Subcommand {");
  if (enumStart === -1) throw new Error("Could not find `enum Subcommand` in waylode-worktree/src/main.rs");
  let depth = 0;
  let i = rustSource.indexOf("{", enumStart);
  let end = i;
  for (; i < rustSource.length; i++) {
    if (rustSource[i] === "{") depth++;
    else if (rustSource[i] === "}") {
      depth--;
      if (depth === 0) {
        end = i;
        break;
      }
    }
  }
  const body = rustSource.slice(rustSource.indexOf("{", enumStart) + 1, end);
  const variants = [];
  let d = 0;
  for (const line of body.split("\n")) {
    if (d === 0) {
      const m = line.match(/^\s+([A-Z][A-Za-z0-9_]*)\b/);
      if (m) variants.push(m[1]);
    }
    for (const ch of line) {
      if (ch === "{") d++;
      else if (ch === "}") d--;
    }
  }

  const usage = extractRustConstString(rustSource, "USAGE");
  /** @type {Map<string, string>} */
  const usageDescriptions = new Map();
  const topLevelCommands = [];
  let section = "";

  for (const line of usage.split("\n")) {
    if (/^[A-Z][A-Z0-9 _()-]+:/.test(line)) {
      section = line.trim();
      continue;
    }
    // 4-space indented command entry: "    create               Create a worktree..."
    const cmdMatch = line.match(/^ {4}([a-z][a-z0-9-]*(?:\s+<[^>]+>|\s+\[[^\]]+\])?)\s{2,}(.+)$/);
    if (cmdMatch) {
      const rawCmd = cmdMatch[1].trim();
      const baseName = rawCmd.split(/\s+/)[0];
      const desc = cmdMatch[2].trim();
      if (section.startsWith("UNIFIED TOP-LEVEL COMMANDS")) {
        topLevelCommands.push({ command: rawCmd, description: desc });
      }
      if (!usageDescriptions.has(baseName)) {
        usageDescriptions.set(baseName, desc);
      }
    }
  }

  const fallbackDescriptions = {
    "mcp-read": "Unified top-level read shortcut forwarding to an MCP read tool (`insights`, `status`, `collisions`, `changes`, `sessions`, `context`, `ledger`, `landed`)",
    pr: "Pull request review cluster, dry-run plan, and execution commands",
  };

  const subcommands = variants.map((variant) => {
    const cliName = pascalToKebab(variant);
    const description =
      usageDescriptions.get(cliName) ??
      fallbackDescriptions[cliName] ??
      `\`${variant}\` subcommand`;
    return { variant, cliName, description };
  });

  return { subcommands, topLevelCommands };
}

/** Parse `SUBCOMMANDS`, `INJECTED_SUBCOMMANDS`, and `summary()` from `src-tauri/src/hooks/mod.rs`. */
export function parseHookSubcommands(hooksSource, claudeHookSource) {
  const subBlock = hooksSource.match(/pub const SUBCOMMANDS\s*:\s*\[&str;\s*\d+\]\s*=\s*\[([\s\S]*?)\];/);
  if (!subBlock) throw new Error("Could not find `pub const SUBCOMMANDS` in src-tauri/src/hooks/mod.rs");
  const subcommands = [...subBlock[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);

  const injBlock = hooksSource.match(/pub const INJECTED_SUBCOMMANDS\s*:\s*\[&str;\s*\d+\]\s*=\s*\[([\s\S]*?)\];/);
  const injected = new Set(injBlock ? [...injBlock[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]) : []);

  const summaryBlock = hooksSource.match(/fn summary\(name: &str\) -> &'static str \{([\s\S]*?)\n\}/);
  /** @type {Map<string, string>} */
  const summaries = new Map();
  if (summaryBlock) {
    const armRe = /"([^"]+)"\s*=>\s*(?:\{\s*)?"([^"]+)"/g;
    let m;
    while ((m = armRe.exec(summaryBlock[1])) !== null) {
      summaries.set(m[1], m[2]);
    }
  }

  const permissionBridgeUnregistered =
    claudeHookSource.includes("permission-bridge") &&
    claudeHookSource.includes("approval-broker.sock");

  return {
    subcommands: subcommands.map((name) => ({
      name,
      injected: injected.has(name),
      summary: summaries.get(name) ?? "",
    })),
    leaseSummary: summaries.get("lease") ?? "lease -- <program> [args]: run a build once a build slot is free",
    permissionBridgeUnregistered,
  };
}

/** Parse `TERM_USAGE` commands from `src-tauri/src/bin/waylode-hook.rs`. */
export function parseHookTermCommands(hookBinSource) {
  const termUsage = extractRustConstString(hookBinSource, "TERM_USAGE");
  const commands = [];
  let inCommands = false;
  for (const line of termUsage.split("\n")) {
    if (line.trim() === "Commands:") {
      inCommands = true;
      continue;
    }
    if (inCommands) {
      if (line.trim() === "" || /^[A-Z]/.test(line)) {
        if (commands.length > 0) break;
        continue;
      }
      const m = line.match(/^\s{2}([a-z][a-z0-9-]*)\s{2,}(.+)$/);
      if (m) commands.push({ command: m[1], description: m[2].trim() });
    }
  }
  return commands;
}

export function generateCliAndBinariesDoc(repoRoot) {
  const manifests = collectCargoManifests(repoRoot);
  const allBins = manifests.flatMap((m) => m.bins).sort((a, b) => compareCodePoints(a.name, b.name));
  const libCrates = manifests
    .filter((m) => m.hasLib && m.manifest !== "src-tauri/Cargo.toml")
    .sort((a, b) => compareCodePoints(a.packageName, b.packageName));

  const worktreeMainRel = "crates/waylode-worktree/src/main.rs";
  const worktreeCli = parseWorktreeCli(readUtf8(path.join(repoRoot, worktreeMainRel)));

  const hooksModRel = "src-tauri/src/hooks/mod.rs";
  const hookBinRel = "src-tauri/src/bin/waylode-hook.rs";
  const claudeHookRel = "src-tauri/src/workbench/claude_hook.rs";
  const hookInfo = parseHookSubcommands(
    readUtf8(path.join(repoRoot, hooksModRel)),
    readUtf8(path.join(repoRoot, claudeHookRel)),
  );
  const termCommands = parseHookTermCommands(readUtf8(path.join(repoRoot, hookBinRel)));

  const gateProxyMainRel = "crates/waylode-gate-proxy/src/main.rs";
  const hasGateProxy = existsSync(path.join(repoRoot, gateProxyMainRel));

  const lines = [
    "<!-- AUTO-GENERATED FILE. DO NOT EDIT DIRECTLY. -->",
    "<!-- Sources: Cargo.toml manifests, crates/waylode-worktree/src/main.rs, src-tauri/src/hooks/mod.rs, src-tauri/src/bin/waylode-hook.rs, crates/waylode-gate-proxy/src/main.rs -->",
    "<!-- Regenerate with: bun run docs:generate -->",
    "",
    "# CLI and Binaries Reference",
    "",
    "Canonical reference for workspace executables, library crates, `waylode-worktree` subcommands, `waylode-hook` subcommands, and `waylode-gate-proxy`.",
    "",
    "## Workspace Binaries",
    "",
    "| Binary | Package | Source | Required Features | Manifest |",
    "| --- | --- | --- | --- | --- |",
  ];

  for (const bin of allBins) {
    const feats = bin.requiredFeatures.length > 0 ? bin.requiredFeatures.map((f) => `\`${f}\``).join(", ") : "none (headless-capable)";
    lines.push(
      `| \`${mdCell(bin.name)}\` | \`${mdCell(bin.packageName)}\` | \`${mdCell(bin.sourcePath)}\` | ${feats} | \`${mdCell(bin.manifest)}\` |`,
    );
  }

  lines.push(
    "",
    "## Workspace Library Crates",
    "",
    "| Crate | Manifest | Description |",
    "| --- | --- | --- |",
  );
  for (const crate of libCrates) {
    lines.push(
      `| \`${mdCell(crate.packageName)}\` | \`${mdCell(crate.manifest)}\` | ${mdCell(crate.description || "—")} |`,
    );
  }

  lines.push(
    "",
    "## `waylode-worktree` CLI",
    "",
    `Parsed from \`${worktreeMainRel}\` (**${worktreeCli.subcommands.length}** \`Subcommand\` variants).`,
  );

  if (worktreeCli.topLevelCommands.length > 0) {
    lines.push(
      "",
      "### Unified Top-Level Commands (`waylode` / `wl`)",
      "",
      "| Command | Description |",
      "| --- | --- |",
    );
    for (const cmd of worktreeCli.topLevelCommands) {
      lines.push(`| \`${mdCell(cmd.command)}\` | ${mdCell(cmd.description)} |`);
    }
  }

  lines.push(
    "",
    `### Subcommand Dispatch Table (${worktreeCli.subcommands.length} variants)`,
    "",
    "| Subcommand | Rust Variant | Description |",
    "| --- | --- | --- |",
  );
  for (const sub of worktreeCli.subcommands) {
    lines.push(
      `| \`${mdCell(sub.cliName)}\` | \`${mdCell(sub.variant)}\` | ${mdCell(sub.description)} |`,
    );
  }

  lines.push(
    "",
    "## `waylode-hook` CLI",
    "",
    `Parsed from \`${hooksModRel}\` (**${hookInfo.subcommands.length}** hook subcommands) and \`${hookBinRel}\`.`,
    "",
    "### Hook Subcommands",
    "",
    "| Subcommand | Injected on Launched Sessions | Summary |",
    "| --- | --- | --- |",
  );
  for (const sub of hookInfo.subcommands) {
    const status = sub.injected
      ? "yes (`INJECTED_SUBCOMMANDS`)"
      : sub.name === "permission-bridge"
        ? "no (unregistered — see note below)"
        : "no";
    lines.push(`| \`${mdCell(sub.name)}\` | ${status} | ${mdCell(sub.summary)} |`);
  }

  if (hookInfo.permissionBridgeUnregistered) {
    lines.push(
      "",
      "> **Why `permission-bridge` is unregistered:** Although `waylode-hook permission-bridge` is compiled into the binary as the sole subcommand allowed to emit a `PermissionRequest` `allow` verdict, it is intentionally **not** registered in `plugins/waylode/hooks/hooks.json` or injected by `src-tauri/src/workbench/claude_hook.rs` until the local `approval-broker.sock` authenticates itself to callers (preventing a local process from pre-binding the socket path and forging `AllowOnce` verdicts).",
    );
  }

  lines.push(
    "",
    "### Unix Lease Wrapper Mode",
    "",
    `- \`waylode-hook ${hookInfo.leaseSummary}\` (Unix-only; dispatched before hook deadlines and signal guards).`,
  );

  if (termCommands.length > 0) {
    lines.push(
      "",
      `### \`waylode-hook term\` Subcommands (${termCommands.length} verbs)`,
      "",
      "| Verb | Description |",
      "| --- | --- |",
    );
    for (const tc of termCommands) {
      lines.push(`| \`${mdCell(tc.command)}\` | ${mdCell(tc.description)} |`);
    }
  }

  if (hasGateProxy) {
    lines.push(
      "",
      "## `waylode-gate-proxy` CLI",
      "",
      `Parsed from \`${gateProxyMainRel}\` (fail-closed stdin/stdout Ed25519 verdict verifier; no sockets, no TLS).`,
      "",
      "- **Flags / Environment:** `--mac-pubkey <64 hex>` (or `WAYLODE_GATE_MAC_PUBKEY`), optional `--deadline-secs <n>` (default `30`, clamped to `600`).",
      "- **Exit Codes:** `0` = no decision, `2` = deny (including any verification or configuration failure), `3` = ask. There is no exit code for allow.",
    );
  }

  return normalizeLf(lines.join("\n"));
}

/* ── 3. Protocols Reference ──────────────────────────────────────────────── */

function walkRsFiles(dirAbs, out = []) {
  if (!existsSync(dirAbs)) return out;
  const entries = readdirSync(dirAbs).sort(compareCodePoints);
  for (const entry of entries) {
    if (entry === "target" || entry === "node_modules" || entry.startsWith(".")) continue;
    const full = path.join(dirAbs, entry);
    const st = statSync(full);
    if (st.isDirectory()) {
      walkRsFiles(full, out);
    } else if (entry.endsWith(".rs")) {
      out.push(full);
    }
  }
  return out;
}

/** Extract `waylode-ptyd` protocol constants from Primary or Labs layout. */
export function parsePtydProtocol(repoRoot) {
  const hostProtoRel = "src-tauri/src/terminal/host/proto.rs";
  const hostProtoSrc = stripCfgTest(readUtf8(path.join(repoRoot, hostProtoRel)));

  // Labs re-exports PROTOCOL from crates/waylode-ptyd-proto/src/lib.rs
  const externalProtoRel = "crates/waylode-ptyd-proto/src/lib.rs";
  let sourceRel = hostProtoRel;
  let protoSrc = hostProtoSrc;
  if (!/pub const PROTOCOL\s*:\s*u32\s*=/.test(hostProtoSrc) && existsSync(path.join(repoRoot, externalProtoRel))) {
    sourceRel = externalProtoRel;
    protoSrc = stripCfgTest(readUtf8(path.join(repoRoot, externalProtoRel)));
  }

  const protocol = protoSrc.match(/pub const PROTOCOL\s*:\s*u32\s*=\s*([^;]+);/)?.[1]?.trim();
  const minSupported = protoSrc.match(/pub const MIN_SUPPORTED_PROTOCOL\s*:\s*u32\s*=\s*([^;]+);/)?.[1]?.trim() ?? null;
  const maxHeaderBytes = protoSrc.match(/pub const MAX_HEADER_BYTES\s*:\s*usize\s*=\s*([^;]+);/)?.[1]?.trim() ?? null;
  const maxPayloadBytes = protoSrc.match(/pub const MAX_PAYLOAD_BYTES\s*:\s*usize\s*=\s*([^;]+);/)?.[1]?.trim() ?? null;

  let compatSourceRel = hostProtoRel;
  let compatProtocols = hostProtoSrc.match(/pub const COMPAT_PROTOCOLS\s*:\s*&\[u32\]\s*=\s*([^;]+);/)?.[1]?.trim() ?? null;
  const legacyRel = "src-tauri/src/terminal/host/legacy.rs";
  if (!compatProtocols && existsSync(path.join(repoRoot, legacyRel))) {
    const legacySrc = stripCfgTest(readUtf8(path.join(repoRoot, legacyRel)));
    compatProtocols = legacySrc.match(/pub const COMPAT_PROTOCOLS\s*:\s*&\[u32\]\s*=\s*([^;]+);/)?.[1]?.trim() ?? null;
    if (compatProtocols) compatSourceRel = legacyRel;
  }

  if (!protocol) {
    throw new Error(`Could not find \`pub const PROTOCOL: u32\` in ${sourceRel}`);
  }

  return {
    sourceRel,
    protocol,
    minSupported,
    maxHeaderBytes,
    maxPayloadBytes,
    compatProtocols,
    compatSourceRel,
  };
}

/** Extract MCP protocol version constants from `src-tauri/src/mcp/mod.rs`. */
export function parseMcpProtocol(repoRoot) {
  const mcpModRel = "src-tauri/src/mcp/mod.rs";
  const src = stripCfgTest(readUtf8(path.join(repoRoot, mcpModRel)));
  const protocolVersion = src.match(/pub const PROTOCOL_VERSION\s*:\s*&str\s*=\s*"([^"]+)";/)?.[1] ?? "";
  const legacyRaw = src.match(/pub const LEGACY_VERSIONS\s*:\s*&\[&str\]\s*=\s*&\[([^\]]*)\];/)?.[1] ?? "";
  const legacyVersions = [...legacyRaw.matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  return { sourceRel: mcpModRel, protocolVersion, legacyVersions };
}

const EXCLUDED_CONST_NAMES = new Set([
  "PRE_TOOL_USE_BROKEN_MAX_VERSION",
  "CLAUDE_FORK_VERIFIED_VERSION",
  "MIN_GIT_VERSION",
  "MIN_CLONE_GIT_VERSION",
  "MIN_SUBMODULE_GIT_VERSION",
  "PROBE_WAYLODE_HOOK_VERSION",
  "PROBE_WAYLODE_MCP_VERSION",
  "CURRENT_VERSION",
  "PKG_VER",
  "SUPPORTED_STORE_SCHEMA",
  "MAX_HEADER_BYTES",
  "MAX_PAYLOAD_BYTES",
  "COMPAT_PROTOCOLS",
  "MIN_SUPPORTED_PROTOCOL",
  "LEGACY_VERSIONS",
]);

const VERSIONED_CONST_NAME_RE =
  /^(?:PROTOCOL|.*_PROTOCOL|PROTOCOL_VERSION|.*_PROTOCOL_VERSION|WIRE_VERSION|FORMAT_VERSION|CONTRACT_VERSION|SCHEMA_VERSION|.*_SCHEMA_VERSION|SCHEMA_ID|.*_SCHEMA_ID|WRITER_VERSION|.*_META_VERSION|ENVELOPE_VERSION|.*_ENVELOPE_VERSION|CONFIG_VERSION|OPENRPC_VERSION|REPLAY_BUNDLE_VERSION|SPLIT_GROUPS_VERSION|AGENT_REGISTRY_VERSION|INTEGRATION_VERSION|RECORD_VERSION|DELTA_VERSION|MASTER_VERSION|MASTER_V3_VERSION|EARLIER_MASTER_VERSION|ACTIVE_DISCLOSURE_VERSION|VERSION)$/;

/** Collect all other versioned protocol/wire/schema constants across `src-tauri/src` and `crates`. */
export function collectVersionedProtocolConstants(repoRoot) {
  const files = [
    ...walkRsFiles(path.join(repoRoot, "src-tauri", "src")),
    ...walkRsFiles(path.join(repoRoot, "crates")),
  ];

  const rows = [];
  const constRe = /^\s*pub const ([A-Z0-9_]+)\s*:\s*([^=]+?)\s*=\s*([^;]+);/gm;

  for (const absPath of files) {
    const relPath = toPosixRelative(repoRoot, absPath);
    // Already covered in dedicated top sections
    if (
      relPath === "src-tauri/src/terminal/host/proto.rs" ||
      relPath === "crates/waylode-ptyd-proto/src/lib.rs" ||
      relPath === "src-tauri/src/mcp/mod.rs"
    ) {
      continue;
    }

    const src = stripCfgTest(readUtf8(absPath));
    let m;
    while ((m = constRe.exec(src)) !== null) {
      const name = m[1].trim();
      const type = m[2].trim();
      const value = m[3].trim();
      if (EXCLUDED_CONST_NAMES.has(name)) continue;
      if (!VERSIONED_CONST_NAME_RE.test(name)) continue;
      if (value.includes("env!(")) continue;
      rows.push({ sourceRel: relPath, name, type, value });
    }
  }

  rows.sort((a, b) => compareCodePoints(a.sourceRel, b.sourceRel) || compareCodePoints(a.name, b.name));
  return rows;
}

export function generateProtocolsDoc(repoRoot) {
  const ptyd = parsePtydProtocol(repoRoot);
  const mcp = parseMcpProtocol(repoRoot);
  const others = collectVersionedProtocolConstants(repoRoot);

  const lines = [
    "<!-- AUTO-GENERATED FILE. DO NOT EDIT DIRECTLY. -->",
    `<!-- Sources: ${ptyd.sourceRel}, ${mcp.sourceRel}, and versioned protocol constants across src-tauri/src/ and crates/ -->`,
    "<!-- Regenerate with: bun run docs:generate -->",
    "",
    "# Wire Protocols and Schema Versions",
    "",
    "Canonical reference for wire protocol versions and versioned schema constants parsed directly from Rust source.",
    "",
    "## `waylode-ptyd` Terminal Host Protocol",
    "",
    `Defined in \`${ptyd.sourceRel}\`.`,
    "",
    "| Constant | Value | Source |",
    "| --- | --- | --- |",
    `| \`PROTOCOL\` | \`${mdCell(ptyd.protocol)}\` | \`${mdCell(ptyd.sourceRel)}\` |`,
  ];

  if (ptyd.minSupported !== null) {
    lines.push(`| \`MIN_SUPPORTED_PROTOCOL\` | \`${mdCell(ptyd.minSupported)}\` | \`${mdCell(ptyd.sourceRel)}\` |`);
  }
  if (ptyd.compatProtocols !== null) {
    lines.push(`| \`COMPAT_PROTOCOLS\` | \`${mdCell(ptyd.compatProtocols)}\` | \`${mdCell(ptyd.compatSourceRel)}\` |`);
  }
  if (ptyd.maxHeaderBytes !== null) {
    lines.push(`| \`MAX_HEADER_BYTES\` | \`${mdCell(ptyd.maxHeaderBytes)}\` | \`${mdCell(ptyd.sourceRel)}\` |`);
  }
  if (ptyd.maxPayloadBytes !== null) {
    lines.push(`| \`MAX_PAYLOAD_BYTES\` | \`${mdCell(ptyd.maxPayloadBytes)}\` | \`${mdCell(ptyd.sourceRel)}\` |`);
  }

  lines.push(
    "",
    "## MCP Protocol (`waylode-mcp`)",
    "",
    `Defined in \`${mcp.sourceRel}\`.`,
    "",
    "| Constant | Value |",
    "| --- | --- |",
    `| \`PROTOCOL_VERSION\` | \`"${mdCell(mcp.protocolVersion)}"\` |`,
    `| \`LEGACY_VERSIONS\` | ${mcp.legacyVersions.map((v) => `\`"${mdCell(v)}"\``).join(", ") || "—"} |`,
    "",
    "## Other Versioned Protocols and Schemas",
    "",
    `Discovered **${others.length}** additional versioned protocol/wire/schema constants across \`src-tauri/src/\` and \`crates/\`.`,
    "",
    "| Source | Constant | Type | Value |",
    "| --- | --- | --- | --- |",
  );

  for (const row of others) {
    lines.push(
      `| \`${mdCell(row.sourceRel)}\` | \`${mdCell(row.name)}\` | \`${mdCell(row.type)}\` | \`${mdCell(row.value)}\` |`,
    );
  }

  return normalizeLf(lines.join("\n"));
}

/* ── Orchestration & CLI ─────────────────────────────────────────────────── */

export function generateAllReferenceDocs(repoRoot = DEFAULT_REPO_ROOT) {
  return [
    { relPath: "docs/reference/MCP_TOOLS.md", content: generateMcpToolsDoc(repoRoot) },
    { relPath: "docs/reference/CLI_AND_BINARIES.md", content: generateCliAndBinariesDoc(repoRoot) },
    { relPath: "docs/reference/PROTOCOLS.md", content: generateProtocolsDoc(repoRoot) },
  ];
}

export function syncReferenceDocs(repoRoot = DEFAULT_REPO_ROOT, { check = false } = {}) {
  const docs = generateAllReferenceDocs(repoRoot);
  const drifted = [];
  const written = [];

  for (const { relPath, content } of docs) {
    const absPath = path.join(repoRoot, relPath);
    const existing = existsSync(absPath) ? readFileSync(absPath, "utf8") : null;
    if (existing !== content) {
      if (check) {
        drifted.push(relPath);
      } else {
        mkdirSync(path.dirname(absPath), { recursive: true });
        writeFileSync(absPath, content, "utf8");
        written.push(relPath);
      }
    }
  }

  return { docs, drifted, written };
}

function main(argv = process.argv.slice(2)) {
  const known = new Set(["--write", "--check"]);
  for (const arg of argv) {
    if (!known.has(arg)) {
      console.error(`Unknown argument: ${arg}`);
      console.error("Usage: node scripts/generate-reference-docs.mjs [--write | --check]");
      process.exit(2);
    }
  }
  const check = argv.includes("--check");
  const { docs, drifted, written } = syncReferenceDocs(DEFAULT_REPO_ROOT, { check });

  if (check) {
    if (drifted.length > 0) {
      console.error("Reference docs are out of date:");
      for (const file of drifted) console.error(`  - ${file}`);
      console.error("Run `bun run docs:generate` and commit the updated files.");
      process.exit(1);
    }
    console.log(`Reference docs are up to date (${docs.length} files checked).`);
    return;
  }

  if (written.length > 0) {
    console.log(`Updated ${written.length} reference doc(s):`);
    for (const file of written) console.log(`  - ${file}`);
  } else {
    console.log(`Reference docs already up to date (${docs.length} files).`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main();
}
