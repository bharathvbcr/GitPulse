/**
 * Modular structured previews for non-edit Mavi permission requests, plus
 * session-rule scope option derivation for `MaviApproval.svelte`.
 *
 * Every non-edit tool renders structured fields instead of a raw JSON dump,
 * with the raw JSON kept behind a collapsed drawer for inspection.
 */
import { isEditTool, shortPath, toolPath } from "./rows";
import { ASK_TOOL } from "./questions";
import type { SessionRuleScope, ToolItem } from "./types";

export interface ToolPreviewField {
  readonly label: string;
  readonly value: string;
  readonly mono?: boolean;
}

export interface ToolPreview {
  readonly kind: string;
  readonly heading: string;
  readonly badge?: string;
  readonly fields: readonly ToolPreviewField[];
  readonly rawJson: string;
}

export interface SessionRuleOption {
  readonly scope: SessionRuleScope;
  readonly label: string;
  readonly detail: string;
}

const MAX_RAW_JSON_CHARS = 8000;
const MAX_FIELD_CHARS = 400;

type PreviewBuilder = (tool: ToolItem, root: string | null) => Omit<ToolPreview, "rawJson">;

function strField(input: Record<string, unknown>, key: string): string | null {
  const val = input[key];
  return typeof val === "string" && val.trim().length > 0 ? val.trim() : null;
}

function numField(input: Record<string, unknown>, key: string): number | null {
  const val = input[key];
  return typeof val === "number" && Number.isFinite(val) ? val : null;
}

function boolField(input: Record<string, unknown>, key: string): boolean | null {
  const val = input[key];
  return typeof val === "boolean" ? val : null;
}

function listField(input: Record<string, unknown>, key: string): string[] {
  const val = input[key];
  if (!Array.isArray(val)) return [];
  return val.filter((v): v is string => typeof v === "string" && v.trim().length > 0).map((v) => v.trim());
}

function clamp(text: string, max = MAX_FIELD_CHARS): string {
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

function formatCompactValue(value: unknown): string {
  if (typeof value === "string") return clamp(value, 240);
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  if (value === null || value === undefined) return "null";
  try {
    return clamp(JSON.stringify(value), 240);
  } catch {
    return String(value);
  }
}

export function parseUrlHost(rawUrl: string): string | null {
  try {
    const parsed = new URL(rawUrl.trim());
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
    const host = parsed.hostname.trim().toLowerCase();
    return host.length > 0 ? host : null;
  } catch {
    return null;
  }
}

export function parseMcpToolName(name: string): { server: string; tool: string } | null {
  if (!name.startsWith("mcp__")) return null;
  const rest = name.slice(5);
  const sep = rest.indexOf("__");
  if (sep <= 0 || sep + 2 >= rest.length) return null;
  return { server: rest.slice(0, sep), tool: rest.slice(sep + 2) };
}

function previewWebFetch(tool: ToolItem): Omit<ToolPreview, "rawJson"> {
  const url = strField(tool.input, "url");
  const host = url ? parseUrlHost(url) : null;
  const prompt = strField(tool.input, "prompt");
  const fields: ToolPreviewField[] = [];
  if (host) fields.push({ label: "Host", value: host, mono: true });
  if (url) fields.push({ label: "URL", value: clamp(url, 320), mono: true });
  if (prompt) fields.push({ label: "Prompt", value: clamp(prompt, 320) });
  return {
    kind: "web_fetch",
    heading: host ? `Fetch ${host}` : "Fetch web page",
    badge: host ?? undefined,
    fields,
  };
}

function previewWebSearch(tool: ToolItem): Omit<ToolPreview, "rawJson"> {
  const query = strField(tool.input, "query");
  const allowed = listField(tool.input, "allowed_domains");
  const blocked = listField(tool.input, "blocked_domains");
  const fields: ToolPreviewField[] = [];
  if (query) fields.push({ label: "Query", value: clamp(query, 320) });
  if (allowed.length > 0) fields.push({ label: "Allowed domains", value: allowed.join(", "), mono: true });
  if (blocked.length > 0) fields.push({ label: "Blocked domains", value: blocked.join(", "), mono: true });
  return {
    kind: "web_search",
    heading: query ? `Search "${clamp(query, 80)}"` : "Web search",
    fields,
  };
}

function previewRead(tool: ToolItem, root: string | null): Omit<ToolPreview, "rawJson"> {
  const path = toolPath(tool);
  const shown = path ? shortPath(path, root) : null;
  const offset = numField(tool.input, "offset");
  const limit = numField(tool.input, "limit");
  const pages = strField(tool.input, "pages");
  const fields: ToolPreviewField[] = [];
  if (shown) fields.push({ label: "File", value: shown, mono: true });
  if (offset !== null || limit !== null) {
    const start = offset ?? 1;
    const range = limit !== null ? `Lines ${start}–${start + limit - 1} (${limit})` : `From line ${start}`;
    fields.push({ label: "Range", value: range, mono: true });
  }
  if (pages) fields.push({ label: "Pages", value: pages, mono: true });
  return {
    kind: "read",
    heading: shown ? `Read ${shown}` : "Read file",
    fields,
  };
}

function previewGrep(tool: ToolItem, root: string | null): Omit<ToolPreview, "rawJson"> {
  const pattern = strField(tool.input, "pattern");
  const path = strField(tool.input, "path");
  const glob = strField(tool.input, "glob");
  const fileType = strField(tool.input, "type");
  const mode = strField(tool.input, "output_mode");
  const fields: ToolPreviewField[] = [];
  if (pattern) fields.push({ label: "Pattern", value: clamp(pattern, 240), mono: true });
  if (path) fields.push({ label: "Path", value: shortPath(path, root), mono: true });
  if (glob) fields.push({ label: "Glob", value: glob, mono: true });
  if (fileType) fields.push({ label: "Type", value: fileType, mono: true });
  if (mode) fields.push({ label: "Output", value: mode, mono: true });
  return {
    kind: "grep",
    heading: pattern ? `Search for ${clamp(pattern, 60)}` : "Search files",
    fields,
  };
}

function previewGlob(tool: ToolItem, root: string | null): Omit<ToolPreview, "rawJson"> {
  const pattern = strField(tool.input, "pattern");
  const path = strField(tool.input, "path");
  const fields: ToolPreviewField[] = [];
  if (pattern) fields.push({ label: "Pattern", value: pattern, mono: true });
  if (path) fields.push({ label: "Path", value: shortPath(path, root), mono: true });
  return {
    kind: "glob",
    heading: pattern ? `Match ${pattern}` : "Match files",
    fields,
  };
}

function previewSubagent(tool: ToolItem): Omit<ToolPreview, "rawJson"> {
  const description = strField(tool.input, "description");
  const subagentType = strField(tool.input, "subagent_type");
  const prompt = strField(tool.input, "prompt");
  const model = strField(tool.input, "model");
  const bg = boolField(tool.input, "run_in_background");
  const fields: ToolPreviewField[] = [];
  if (subagentType) fields.push({ label: "Agent type", value: subagentType, mono: true });
  if (description) fields.push({ label: "Description", value: clamp(description, 240) });
  if (model) fields.push({ label: "Model", value: model, mono: true });
  if (bg === true) fields.push({ label: "Execution", value: "Background" });
  if (prompt) fields.push({ label: "Prompt", value: clamp(prompt, 360) });
  return {
    kind: "subagent",
    heading: description ? clamp(description, 80) : `Run ${tool.name}`,
    badge: subagentType ?? tool.name,
    fields,
  };
}

function previewMcp(tool: ToolItem): Omit<ToolPreview, "rawJson"> {
  const parsed = parseMcpToolName(tool.name);
  const fields: ToolPreviewField[] = [];
  if (parsed) {
    fields.push({ label: "Server", value: parsed.server, mono: true });
    fields.push({ label: "Tool", value: parsed.tool, mono: true });
  }
  const entries = Object.entries(tool.input).slice(0, 6);
  for (const [key, value] of entries) {
    fields.push({ label: key, value: formatCompactValue(value), mono: typeof value !== "string" });
  }
  return {
    kind: "mcp",
    heading: parsed ? `${parsed.server} · ${parsed.tool}` : tool.name,
    badge: parsed ? `MCP · ${parsed.server}` : "MCP",
    fields,
  };
}

function previewGeneric(tool: ToolItem): Omit<ToolPreview, "rawJson"> {
  const fields: ToolPreviewField[] = Object.entries(tool.input)
    .slice(0, 8)
    .map(([key, value]) => ({
      label: key,
      value: formatCompactValue(value),
      mono: typeof value !== "string",
    }));
  return {
    kind: "generic",
    heading: tool.name,
    fields,
  };
}

const PREVIEW_REGISTRY: Readonly<Record<string, PreviewBuilder>> = {
  WebFetch: previewWebFetch,
  WebSearch: previewWebSearch,
  Read: previewRead,
  Grep: previewGrep,
  Glob: previewGlob,
  Task: previewSubagent,
  Agent: previewSubagent,
};

/**
 * Builds a structured preview for any non-edit, non-Bash permission request.
 * Returns `null` for `Bash`, edit tools, `AskUserQuestion`, and hidden-input
 * requests (which have dedicated renderers in `MaviApproval.svelte`).
 */
export function buildToolPreview(tool: ToolItem, root: string | null): ToolPreview | null {
  if (tool.name === "Bash" || tool.name === ASK_TOOL || isEditTool(tool.name)) {
    return null;
  }
  if (tool.approval?.hiddenBytes !== undefined) {
    return null;
  }
  const raw = JSON.stringify(tool.input ?? {}, null, 2);
  const rawJson = raw.length > MAX_RAW_JSON_CHARS ? `${raw.slice(0, MAX_RAW_JSON_CHARS)}\n…` : raw;
  const builder = PREVIEW_REGISTRY[tool.name];
  const base = builder
    ? builder(tool, root)
    : tool.name.startsWith("mcp__")
      ? previewMcp(tool)
      : previewGeneric(tool);
  return { ...base, rawJson };
}

/**
 * Mirrors the Rust host's shell-metacharacter check so the UI only offers
 * Bash session rules when the host will accept them.
 */
export function hasBashShellMetacharacters(command: string): boolean {
  let inSingle = false;
  let inDouble = false;
  let escaped = false;
  for (let i = 0; i < command.length; i++) {
    const ch = command[i]!;
    if (ch === "\n" || ch === "\r" || ch === "\0") return true;
    if (escaped) {
      escaped = false;
      continue;
    }
    if (inSingle) {
      if (ch === "'") inSingle = false;
      continue;
    }
    if (ch === "\\") {
      escaped = true;
      continue;
    }
    if (inDouble) {
      if (ch === '"') inDouble = false;
      else if (ch === "`") return true;
      else if (ch === "$" && (command[i + 1] === "(" || command[i + 1] === "{")) return true;
      continue;
    }
    if (ch === "'") inSingle = true;
    else if (ch === '"') inDouble = true;
    else if (";|&<>()`".includes(ch)) return true;
    else if (ch === "$" && (command[i + 1] === "(" || command[i + 1] === "{")) return true;
  }
  return inSingle || inDouble || escaped;
}

const READ_ONLY_GIT_SUBS = new Set(["status", "diff", "log", "branch", "show", "rev-parse", "ls-files"]);
const READ_ONLY_BINS = new Set(["ls", "pwd", "wc", "head", "tail", "cat", "rg", "grep", "stat", "file", "which", "find"]);

function readOnlyBashFamilyHint(command: string): string | null {
  const trimmed = command.trim();
  if (!trimmed || hasBashShellMetacharacters(trimmed)) return null;
  const parts = trimmed.split(/\s+/);
  const head = parts[0];
  if (!head || head.includes("=")) return null;
  if (head === "git") {
    const sub = parts[1];
    if (!sub || !READ_ONLY_GIT_SUBS.has(sub)) return null;
    if (parts.slice(2).some((a) => /^(-[dDmMcCf]|--delete|--move|--copy|--force|--output|--exec|--upload-pack|--receive-pack)/.test(a))) {
      return null;
    }
    return `git ${sub}`;
  }
  if (!READ_ONLY_BINS.has(head)) return null;
  if (head === "find" && parts.slice(1).some((a) => /^-(exec|execdir|ok|okdir|delete|fls|fprint|fprint0|fprintf)$/.test(a))) {
    return null;
  }
  if (head === "rg" && parts.slice(1).some((a) => a === "--pre" || a.startsWith("--pre="))) {
    return null;
  }
  return head;
}

function filePrefixPreview(rawPath: string, root: string | null): string | null {
  const slash = rawPath.trim().replace(/\\/g, "/");
  if (!slash || slash.split("/").includes("..")) return null;
  const shown = shortPath(slash, root);
  if (shown.endsWith("/")) return shown;
  const idx = shown.lastIndexOf("/");
  return idx > 0 ? `${shown.slice(0, idx)}/` : shown;
}

/**
 * Returns the "Remember for session" scope options the host can create for
 * this approval request. Empty for `AskUserQuestion`, hidden-input requests,
 * or chained/unparseable `Bash` commands.
 */
export function sessionRuleOptionsFor(tool: ToolItem, root: string | null): SessionRuleOption[] {
  if (tool.name === ASK_TOOL || tool.approval?.hiddenBytes !== undefined) {
    return [];
  }
  if (tool.name === "WebFetch") {
    const url = strField(tool.input, "url");
    const host = url ? parseUrlHost(url) : null;
    return host
      ? [{ scope: "domain_host", label: `Allow host ${host}`, detail: `WebFetch on ${host}` }]
      : [];
  }
  if (tool.name === "Bash") {
    const cmd = strField(tool.input, "command");
    if (!cmd || hasBashShellMetacharacters(cmd) || /^\S+=/.test(cmd)) {
      return [];
    }
    const options: SessionRuleOption[] = [
      {
        scope: "exact_command",
        label: "Allow exact command",
        detail: clamp(cmd, 80),
      },
    ];
    const family = readOnlyBashFamilyHint(cmd);
    if (family) {
      options.push({
        scope: "read_only_command",
        label: `Allow read-only \`${family}\``,
        detail: `Read-only ${family} commands`,
      });
    }
    return options;
  }
  if (tool.name.startsWith("mcp__")) {
    const parsed = parseMcpToolName(tool.name);
    const pretty = parsed ? `${parsed.server}/${parsed.tool}` : tool.name;
    return [
      {
        scope: "exact_tool",
        label: `Allow MCP tool ${pretty}`,
        detail: tool.name,
      },
    ];
  }
  const path = toolPath(tool);
  if (path) {
    const prefix = filePrefixPreview(path, root);
    if (prefix) {
      return [
        {
          scope: "file_prefix",
          label: `Allow ${tool.name} under ${prefix}`,
          detail: prefix,
        },
      ];
    }
  }
  return [
    {
      scope: "exact_tool",
      label: `Allow ${tool.name} for session`,
      detail: tool.name,
    },
  ];
}
