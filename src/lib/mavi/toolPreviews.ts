/**
 * Modular structured preview registry for Mavi tool approval prompts.
 *
 * Non-edit, non-Bash tools (`WebFetch`, `WebSearch`, `Read`, `Grep`, `Glob`,
 * `Task`, `Agent`, `mcp__*`, and unknown fallbacks) render as human-readable
 * key-value fields rather than a raw 2,000-character JSON dump, while keeping
 * the full formatted JSON available inside a collapsed Raw JSON drawer.
 */
import { shortPath } from "./rows";
import type { ToolItem } from "./types";

export interface ToolPreviewField {
  readonly label: string;
  readonly value: string;
  /** Render in monospace (paths, URLs, patterns, arguments). */
  readonly mono?: boolean;
  /** Render as a scrollable multi-line block (prompts, long arguments). */
  readonly multiline?: boolean;
}

export interface ToolPreview {
  /** Human-readable heading for the tool family or MCP tool name. */
  readonly title: string;
  /** Optional secondary badge (e.g. MCP server name). */
  readonly badge?: string;
  /** Ordered key-value fields to display in the approval body. */
  readonly fields: readonly ToolPreviewField[];
  /** Pretty-printed raw JSON for the collapsed Raw JSON drawer. */
  readonly rawJson: string;
}

type PreviewFormatter = (
  input: Record<string, unknown>,
  root: string | null,
  toolName: string,
) => Omit<ToolPreview, "rawJson">;

const MAX_RAW_JSON_CHARS = 16_000;

function nonEmptyString(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value : null;
}

function stringArray(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === "string" && item.trim().length > 0);
}

function formatScalarOrJson(value: unknown): { text: string; mono: boolean; multiline: boolean } {
  if (typeof value === "string") {
    return {
      text: value,
      mono: value.includes("/") || value.startsWith("http://") || value.startsWith("https://"),
      multiline: value.includes("\n") || value.length > 120,
    };
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return { text: String(value), mono: true, multiline: false };
  }
  if (value === null) {
    return { text: "null", mono: true, multiline: false };
  }
  const serialized = JSON.stringify(value, null, 2) ?? String(value);
  return {
    text: serialized,
    mono: true,
    multiline: serialized.includes("\n") || serialized.length > 80,
  };
}

function formatGenericFields(input: Record<string, unknown>, root: string | null): ToolPreviewField[] {
  const fields: ToolPreviewField[] = [];
  for (const [key, value] of Object.entries(input)) {
    if (value === undefined) continue;
    if (typeof value === "string" && (key === "file_path" || key === "path" || key === "notebook_path")) {
      fields.push({ label: key, value: shortPath(value, root), mono: true });
      continue;
    }
    const formatted = formatScalarOrJson(value);
    fields.push({
      label: key,
      value: formatted.text,
      mono: formatted.mono,
      multiline: formatted.multiline,
    });
  }
  if (fields.length === 0) {
    fields.push({ label: "Arguments", value: "(none)" });
  }
  return fields;
}

function formatReadRange(input: Record<string, unknown>): string | null {
  const offset = typeof input.offset === "number" && Number.isFinite(input.offset) ? input.offset : null;
  const limit = typeof input.limit === "number" && Number.isFinite(input.limit) ? input.limit : null;
  if (offset !== null && limit !== null) return `from line ${offset} (${limit} lines)`;
  if (offset !== null) return `from line ${offset}`;
  if (limit !== null) return `first ${limit} lines`;
  return null;
}

const TOOL_PREVIEW_REGISTRY: Readonly<Record<string, PreviewFormatter>> = {
  WebFetch: (input) => {
    const fields: ToolPreviewField[] = [];
    const url = nonEmptyString(input.url);
    if (url) fields.push({ label: "URL", value: url, mono: true });
    const prompt = nonEmptyString(input.prompt);
    if (prompt) fields.push({ label: "Prompt", value: prompt, multiline: prompt.includes("\n") || prompt.length > 100 });
    return {
      title: "Web fetch",
      fields: fields.length > 0 ? fields : formatGenericFields(input, null),
    };
  },

  WebSearch: (input) => {
    const fields: ToolPreviewField[] = [];
    const query = nonEmptyString(input.query);
    if (query) fields.push({ label: "Query", value: query });
    const allowed = stringArray(input.allowed_domains);
    if (allowed.length > 0) fields.push({ label: "Allowed domains", value: allowed.join(", "), mono: true });
    const blocked = stringArray(input.blocked_domains);
    if (blocked.length > 0) fields.push({ label: "Blocked domains", value: blocked.join(", "), mono: true });
    return {
      title: "Web search",
      fields: fields.length > 0 ? fields : formatGenericFields(input, null),
    };
  },

  Read: (input, root) => {
    const fields: ToolPreviewField[] = [];
    const path = nonEmptyString(input.file_path ?? input.notebook_path ?? input.path);
    if (path) fields.push({ label: "Path", value: shortPath(path, root), mono: true });
    const range = formatReadRange(input);
    if (range) fields.push({ label: "Lines", value: range, mono: true });
    const pages = nonEmptyString(input.pages);
    if (pages) fields.push({ label: "Pages", value: pages, mono: true });
    return {
      title: "Read file",
      fields: fields.length > 0 ? fields : formatGenericFields(input, root),
    };
  },

  NotebookRead: (input, root) => TOOL_PREVIEW_REGISTRY.Read!(input, root, "NotebookRead"),

  Grep: (input, root) => {
    const fields: ToolPreviewField[] = [];
    const pattern = nonEmptyString(input.pattern);
    if (pattern) fields.push({ label: "Pattern", value: pattern, mono: true });
    const path = nonEmptyString(input.path);
    if (path) fields.push({ label: "Path", value: shortPath(path, root), mono: true });
    const glob = nonEmptyString(input.glob);
    if (glob) fields.push({ label: "Glob", value: glob, mono: true });
    const fileType = nonEmptyString(input.type);
    if (fileType) fields.push({ label: "Type", value: fileType, mono: true });
    const outputMode = nonEmptyString(input.output_mode);
    if (outputMode) fields.push({ label: "Output", value: outputMode, mono: true });
    return {
      title: "Search files",
      fields: fields.length > 0 ? fields : formatGenericFields(input, root),
    };
  },

  Glob: (input, root) => {
    const fields: ToolPreviewField[] = [];
    const pattern = nonEmptyString(input.pattern);
    if (pattern) fields.push({ label: "Pattern", value: pattern, mono: true });
    const path = nonEmptyString(input.path);
    if (path) fields.push({ label: "Path", value: shortPath(path, root), mono: true });
    return {
      title: "Find files",
      fields: fields.length > 0 ? fields : formatGenericFields(input, root),
    };
  },

  Task: (input) => {
    const fields: ToolPreviewField[] = [];
    const description = nonEmptyString(input.description);
    if (description) fields.push({ label: "Description", value: description });
    const subagentType = nonEmptyString(input.subagent_type);
    if (subagentType) fields.push({ label: "Agent", value: subagentType, mono: true });
    const model = nonEmptyString(input.model);
    if (model) fields.push({ label: "Model", value: model, mono: true });
    const prompt = nonEmptyString(input.prompt);
    if (prompt) fields.push({ label: "Prompt", value: prompt, multiline: true });
    return {
      title: "Subagent",
      fields: fields.length > 0 ? fields : formatGenericFields(input, null),
    };
  },

  Agent: (input, root) => TOOL_PREVIEW_REGISTRY.Task!(input, root, "Agent"),
};

/** Parses `mcp__<server>__<tool>` into server and tool parts when well-formed. */
export function parseMcpToolName(name: string): { server: string; tool: string } | null {
  if (!name.startsWith("mcp__")) return null;
  const rest = name.slice(5);
  const sep = rest.indexOf("__");
  if (sep <= 0 || sep + 2 >= rest.length) return null;
  return {
    server: rest.slice(0, sep),
    tool: rest.slice(sep + 2),
  };
}

function formatMcpPreview(input: Record<string, unknown>, root: string | null, toolName: string): Omit<ToolPreview, "rawJson"> {
  const parsed = parseMcpToolName(toolName);
  return {
    title: parsed ? parsed.tool : toolName,
    badge: parsed ? `MCP · ${parsed.server}` : "MCP",
    fields: formatGenericFields(input, root),
  };
}

function serializeRawJson(input: Record<string, unknown>): string {
  const raw = JSON.stringify(input, null, 2) ?? "{}";
  return raw.length > MAX_RAW_JSON_CHARS ? `${raw.slice(0, MAX_RAW_JSON_CHARS)}\n…` : raw;
}

/**
 * Formats a tool call's input into a structured key-value preview plus raw JSON
 * for the approval card's collapsed Raw JSON drawer.
 */
export function formatToolPreview(
  tool: Pick<ToolItem, "name" | "input">,
  root: string | null,
): ToolPreview {
  const input = tool.input ?? {};
  const rawJson = serializeRawJson(input);
  const exact = TOOL_PREVIEW_REGISTRY[tool.name];
  if (exact) {
    return { ...exact(input, root, tool.name), rawJson };
  }
  if (tool.name.startsWith("mcp__")) {
    return { ...formatMcpPreview(input, root, tool.name), rawJson };
  }
  return {
    title: tool.name,
    fields: formatGenericFields(input, root),
    rawJson,
  };
}
