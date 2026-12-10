/**
 * Structured, human-readable previews for non-Bash, non-edit Mavi approval
 * prompts, plus safe read-only mode-switch hint resolution.
 *
 * Keeps raw JSON out of the primary approval viewport while preserving full
 * payload inspection inside a collapsed Raw JSON drawer. Mode hints never
 * bypass `maviModesFor(remote)` or suggest unattended modes.
 */
import { maviModesFor, type MaviModeId } from "./client";
import { isEditTool, shortPath } from "./rows";
import type { ToolItem } from "./types";

export interface ToolPreviewField {
  readonly label: string;
  readonly value: string;
  /** Monospace styling for URLs, file paths, patterns, and identifiers. */
  readonly mono?: boolean;
  /** Multi-line pre-wrapped block for prompts or longer text values. */
  readonly multiline?: boolean;
  /** Raw value to copy when this field exposes a copy action. */
  readonly copyValue?: string;
  /** Accessible noun for the copy button (e.g. "URL", "path", "pattern"). */
  readonly copyLabel?: string;
}

export interface ToolPreview {
  /** Human-readable tool family label (e.g. "Web fetch", "MCP tool"). */
  readonly family: string;
  /** Structured labeled fields in display order. */
  readonly fields: readonly ToolPreviewField[];
  /** Pretty-printed JSON representation for the collapsed Raw JSON drawer. */
  readonly rawJson: string;
}

export interface ModeSwitchHint {
  readonly id: MaviModeId;
  readonly label: string;
}

const MAX_RAW_JSON_CHARS = 16_000;
const MAX_FIELD_TEXT_CHARS = 600;
const MAX_SCALAR_VALUE_CHARS = 240;
const MAX_GENERIC_FIELDS = 8;

const COPYABLE_KEY_LABELS: Record<string, string> = {
  url: "URL",
  uri: "URI",
  file_path: "path",
  notebook_path: "path",
  path: "path",
  pattern: "pattern",
  query: "query",
  command: "command",
};

const MONO_KEYS = new Set([
  "url",
  "uri",
  "file_path",
  "notebook_path",
  "path",
  "pattern",
  "glob",
  "type",
  "output_mode",
  "model",
  "subagent_type",
  "cell_id",
  "repo",
  "branch",
  "ref",
  "id",
]);

function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function nonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function stringList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value
    .map((entry) => nonEmptyString(entry))
    .filter((entry): entry is string => entry !== null);
}

function clip(text: string, max: number): string {
  if (text.length <= max) return text;
  return `${text.slice(0, max - 1)}…`;
}

/**
 * Safely pretty-prints a tool input payload for the Raw JSON drawer.
 * Never throws on circular references, BigInt values, or malformed inputs.
 */
export function safeFormatJson(value: unknown): string {
  try {
    const formatted = JSON.stringify(
      value ?? {},
      (_key, item: unknown) => (typeof item === "bigint" ? item.toString() : item),
      2,
    );
    if (formatted === undefined) return "{}";
    return formatted.length > MAX_RAW_JSON_CHARS
      ? `${formatted.slice(0, MAX_RAW_JSON_CHARS)}\n…`
      : formatted;
  } catch {
    return "[Unserializable input]";
  }
}

function formatGenericValue(value: unknown, key: string, root: string | null): { text: string; mono: boolean; multiline: boolean } | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return null;
    const isPath = key === "file_path" || key === "notebook_path" || key === "path";
    const display = isPath ? shortPath(trimmed, root) : trimmed;
    const multiline = display.includes("\n") || display.length > 140;
    return {
      text: clip(display, multiline ? MAX_FIELD_TEXT_CHARS : MAX_SCALAR_VALUE_CHARS),
      mono: isPath || MONO_KEYS.has(key),
      multiline,
    };
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return { text: String(value), mono: true, multiline: false };
  }
  if (Array.isArray(value)) {
    if (value.length === 0) return null;
    const scalars = value.every((v) => typeof v === "string" || typeof v === "number" || typeof v === "boolean");
    if (scalars) {
      return { text: clip(value.map(String).join(", "), MAX_SCALAR_VALUE_CHARS), mono: true, multiline: false };
    }
    try {
      return { text: clip(JSON.stringify(value), MAX_SCALAR_VALUE_CHARS), mono: true, multiline: false };
    } catch {
      return { text: `[${value.length} items]`, mono: true, multiline: false };
    }
  }
  if (typeof value === "object") {
    try {
      const compact = JSON.stringify(value);
      if (compact === "{}") return null;
      return { text: clip(compact, MAX_SCALAR_VALUE_CHARS), mono: true, multiline: false };
    } catch {
      return { text: "[Object]", mono: true, multiline: false };
    }
  }
  return { text: clip(String(value), MAX_SCALAR_VALUE_CHARS), mono: true, multiline: false };
}

function humanizeKey(key: string): string {
  const spaced = key.replace(/[_-]+/g, " ").replace(/\s+/g, " ").trim();
  if (!spaced) return key;
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

function extractGenericFields(
  input: Record<string, unknown>,
  root: string | null,
  skipKeys: ReadonlySet<string> = new Set(),
  limit = MAX_GENERIC_FIELDS,
): ToolPreviewField[] {
  const fields: ToolPreviewField[] = [];
  for (const [key, rawValue] of Object.entries(input)) {
    if (skipKeys.has(key)) continue;
    if (fields.length >= limit) break;
    const formatted = formatGenericValue(rawValue, key, root);
    if (!formatted) continue;
    const copyLabel = COPYABLE_KEY_LABELS[key];
    const copyValue = copyLabel && typeof rawValue === "string" ? rawValue.trim() : undefined;
    fields.push({
      label: humanizeKey(key),
      value: formatted.text,
      mono: formatted.mono,
      multiline: formatted.multiline,
      ...(copyValue ? { copyValue, copyLabel } : {}),
    });
  }
  return fields;
}

function parseMcpToolName(name: string): { server: string; tool: string | null } {
  const rest = name.slice("mcp__".length);
  const sep = rest.indexOf("__");
  if (sep === -1) {
    return { server: rest || "mcp", tool: null };
  }
  const server = rest.slice(0, sep) || "mcp";
  const tool = rest.slice(sep + 2) || null;
  return { server, tool };
}

function formatLineRange(offset: number | null, limit: number | null): string | null {
  if (offset !== null && limit !== null) {
    const start = Math.max(1, Math.trunc(offset));
    const count = Math.max(1, Math.trunc(limit));
    return `Lines ${start}–${start + count - 1} (${count})`;
  }
  if (offset !== null) return `From line ${Math.max(1, Math.trunc(offset))}`;
  if (limit !== null) return `Up to ${Math.max(1, Math.trunc(limit))} lines`;
  return null;
}

/**
 * Formats a tool call's input into structured labeled fields for `MaviApproval`.
 * Supports `WebFetch`, `WebSearch`, `Read`, `NotebookRead`, `Grep`, `Glob`,
 * `Task`, `Agent`, `mcp__*`, and generic fallback tools.
 */
export function buildToolPreview(
  tool: Pick<ToolItem, "name" | "input">,
  root: string | null = null,
): ToolPreview {
  const input = asRecord(tool.input);
  const rawJson = safeFormatJson(tool.input);
  const fields: ToolPreviewField[] = [];

  switch (tool.name) {
    case "WebFetch": {
      const url = nonEmptyString(input.url);
      const prompt = nonEmptyString(input.prompt);
      const used = new Set<string>();
      if (url) {
        used.add("url");
        fields.push({ label: "URL", value: url, mono: true, copyValue: url, copyLabel: "URL" });
      }
      if (prompt) {
        used.add("prompt");
        fields.push({ label: "Prompt", value: clip(prompt, MAX_FIELD_TEXT_CHARS), multiline: true });
      }
      const extras = extractGenericFields(input, root, used, 4);
      fields.push(...extras);
      return {
        family: "Web fetch",
        fields: fields.length ? fields : extractGenericFields(input, root),
        rawJson,
      };
    }

    case "WebSearch": {
      const query = nonEmptyString(input.query);
      const allowed = stringList(input.allowed_domains);
      const blocked = stringList(input.blocked_domains);
      if (query) {
        fields.push({ label: "Query", value: query, copyValue: query, copyLabel: "query" });
      }
      if (allowed.length) {
        fields.push({ label: "Allowed domains", value: allowed.join(", "), mono: true });
      }
      if (blocked.length) {
        fields.push({ label: "Blocked domains", value: blocked.join(", "), mono: true });
      }
      return {
        family: "Web search",
        fields: fields.length ? fields : extractGenericFields(input, root),
        rawJson,
      };
    }

    case "Read": {
      const filePath = nonEmptyString(input.file_path) ?? nonEmptyString(input.path);
      const range = formatLineRange(finiteNumber(input.offset), finiteNumber(input.limit));
      const pages = nonEmptyString(input.pages);
      if (filePath) {
        fields.push({
          label: "File",
          value: shortPath(filePath, root),
          mono: true,
          copyValue: filePath,
          copyLabel: "path",
        });
      }
      if (range) {
        fields.push({ label: "Range", value: range });
      }
      if (pages) {
        fields.push({ label: "Pages", value: pages, mono: true });
      }
      return {
        family: "Read file",
        fields: fields.length ? fields : extractGenericFields(input, root),
        rawJson,
      };
    }

    case "NotebookRead": {
      const nbPath = nonEmptyString(input.notebook_path) ?? nonEmptyString(input.file_path) ?? nonEmptyString(input.path);
      const cellId = nonEmptyString(input.cell_id);
      if (nbPath) {
        fields.push({
          label: "Notebook",
          value: shortPath(nbPath, root),
          mono: true,
          copyValue: nbPath,
          copyLabel: "path",
        });
      }
      if (cellId) {
        fields.push({ label: "Cell", value: cellId, mono: true });
      }
      return {
        family: "Read notebook",
        fields: fields.length ? fields : extractGenericFields(input, root),
        rawJson,
      };
    }

    case "Grep": {
      const pattern = nonEmptyString(input.pattern);
      const path = nonEmptyString(input.path);
      const glob = nonEmptyString(input.glob);
      const fileType = nonEmptyString(input.type);
      const outputMode = nonEmptyString(input.output_mode);
      const headLimit = finiteNumber(input.head_limit);
      const flags: string[] = [];
      if (input["-i"] === true || input.case_insensitive === true) flags.push("case-insensitive");
      if (input.multiline === true) flags.push("multiline");
      if (headLimit !== null) flags.push(`limit ${Math.trunc(headLimit)}`);

      if (pattern) {
        fields.push({ label: "Pattern", value: pattern, mono: true, copyValue: pattern, copyLabel: "pattern" });
      }
      if (path) {
        fields.push({ label: "Path", value: shortPath(path, root), mono: true, copyValue: path, copyLabel: "path" });
      }
      if (glob || fileType) {
        fields.push({ label: "Filter", value: [glob, fileType ? `type:${fileType}` : null].filter(Boolean).join(" · "), mono: true });
      }
      if (outputMode) {
        fields.push({ label: "Mode", value: outputMode, mono: true });
      }
      if (flags.length) {
        fields.push({ label: "Flags", value: flags.join(", ") });
      }
      return {
        family: "Search text",
        fields: fields.length ? fields : extractGenericFields(input, root),
        rawJson,
      };
    }

    case "Glob": {
      const pattern = nonEmptyString(input.pattern);
      const path = nonEmptyString(input.path);
      if (pattern) {
        fields.push({ label: "Pattern", value: pattern, mono: true, copyValue: pattern, copyLabel: "pattern" });
      }
      if (path) {
        fields.push({ label: "Path", value: shortPath(path, root), mono: true, copyValue: path, copyLabel: "path" });
      }
      return {
        family: "Find files",
        fields: fields.length ? fields : extractGenericFields(input, root),
        rawJson,
      };
    }

    case "Task":
    case "Agent": {
      const description = nonEmptyString(input.description);
      const subagentType = nonEmptyString(input.subagent_type);
      const model = nonEmptyString(input.model);
      const prompt = nonEmptyString(input.prompt);
      const isolation = nonEmptyString(input.isolation);
      const background = input.run_in_background === true;

      if (description) {
        fields.push({
          label: "Description",
          value: description,
          ...(!prompt ? { copyValue: description, copyLabel: "description" } : {}),
        });
      }
      if (subagentType) {
        fields.push({ label: "Agent", value: subagentType, mono: true });
      }
      if (model) {
        fields.push({ label: "Model", value: model, mono: true });
      }
      if (isolation || background) {
        const modeParts = [background ? "Background" : null, isolation ? `Isolation: ${isolation}` : null].filter(Boolean);
        fields.push({ label: "Execution", value: modeParts.join(" · ") });
      }
      if (prompt) {
        fields.push({
          label: "Prompt",
          value: clip(prompt, MAX_FIELD_TEXT_CHARS),
          multiline: true,
          copyValue: prompt,
          copyLabel: "prompt",
        });
      }
      return {
        family: "Subagent",
        fields: fields.length ? fields : extractGenericFields(input, root),
        rawJson,
      };
    }

    default: {
      if (tool.name.startsWith("mcp__")) {
        const { server, tool: mcpTool } = parseMcpToolName(tool.name);
        fields.push({ label: "Server", value: server, mono: true });
        if (mcpTool) {
          fields.push({ label: "Tool", value: mcpTool, mono: true });
        }
        fields.push(...extractGenericFields(input, root, new Set(), MAX_GENERIC_FIELDS));
        return {
          family: "MCP tool",
          fields,
          rawJson,
        };
      }
      return {
        family: tool.name || "Tool",
        fields: extractGenericFields(input, root),
        rawJson,
      };
    }
  }
}

/**
 * Resolves a safe one-click mode-switch hint for an approval card.
 *
 * Only edit tools in `ask` (or wire `"default"`) mode qualify for switching to
 * `edit` ("Edit files"), and the target mode is always filtered through
 * `maviModesFor(remote)` so SSH threads can never be offered unattended modes
 * (`auto_review`, `preapproved`, `bypass`).
 */
export function modeHintForApproval(
  tool: Pick<ToolItem, "name" | "approval">,
  currentMode: string | null | undefined,
  remote: boolean,
): ModeSwitchHint | null {
  if (!isEditTool(tool.name)) return null;
  if (currentMode !== "ask" && currentMode !== "default") return null;

  const suggested = tool.approval?.suggestedModes;
  const candidate: MaviModeId | null =
    suggested && suggested.length > 0
      ? (suggested.find((mode) => mode === "edit") ?? null)
      : "edit";
  if (!candidate) return null;

  const allowed = maviModesFor(remote);
  const match = allowed.find((m) => m.id === candidate);
  return match ? { id: match.id, label: match.label } : null;
}
