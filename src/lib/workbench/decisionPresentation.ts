/**
 * Formats an `AgentDecision` payload into a scannable, human-readable summary
 * modeled on `MaviApproval.svelte`: commands, file edits (with proposed hunks
 * when present), tool invocations, and user questions.
 *
 * Never throws on malformed or unrecognized payloads: the raw JSON and SHA-256
 * digest remain available in the card's collapsible disclosures for auditability.
 */
import { hunksFromInput } from "../mavi/changes";
import { isEditTool, shortPath } from "../mavi/rows";
import type { AgentDecision } from "./client";

export type DecisionCategory = "command" | "edit" | "tool" | "question" | "generic" | "malformed";

/** Workbench-owned diff hunk shape so callers do not depend on Mavi internals. */
export interface DecisionHunk {
  readonly oldStart: number;
  readonly oldLines: number;
  readonly newStart: number;
  readonly newLines: number;
  readonly lines: readonly string[];
}

export interface DecisionQuestionSummary {
  readonly prompt: string;
  readonly options: readonly string[];
}

export interface DecisionPresentation {
  readonly category: DecisionCategory;
  /** Short human-readable summary headline for the card. */
  readonly headline: string;
  /** Optional explanation, reason, or description carried by the request. */
  readonly description: string | null;
  /** Shell command to execute, when this is a command permission request. */
  readonly command: string | null;
  /** File paths targeted by an edit or file-change request. */
  readonly files: readonly string[];
  /** Proposed diff hunks extracted from edit or file-change inputs. */
  readonly hunks: readonly DecisionHunk[];
  /** Scope-changing parameters (for example `replace_all: true`) the reviewer should see before approving. */
  readonly scopeNotes: readonly string[];
  /** Question prompts extracted from question requests. */
  readonly questions: readonly DecisionQuestionSummary[];
  /** True when the raw payload was not a valid JSON object. */
  readonly malformed: boolean;
}

type JsonRecord = Record<string, unknown>;

function asRecord(value: unknown): JsonRecord | null {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as JsonRecord) : null;
}

function asNonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

const PLAIN_ARG_RE = /^[A-Za-z0-9_./:=,@%+-]+$/;

function formatArgvPart(arg: string): string {
  if (arg.length === 0) return "''";
  if (PLAIN_ARG_RE.test(arg)) return arg;
  return `'${arg.replace(/'/g, "'\\''")}'`;
}

function formatCommand(value: unknown): string | null {
  const direct = asNonEmptyString(value);
  if (direct) return direct;
  if (Array.isArray(value)) {
    const parts = value.filter((part): part is string => typeof part === "string");
    if (parts.length > 0 && parts.some((part) => part.length > 0)) {
      return parts.map(formatArgvPart).join(" ");
    }
  }
  return null;
}

function extractToolEnvelope(
  parsed: JsonRecord,
): { toolName: string; input: JsonRecord; description: string | null } | null {
  const controlReq = asRecord(parsed.request);
  if (controlReq) {
    const toolName = asNonEmptyString(controlReq.tool_name) ?? asNonEmptyString(controlReq.name);
    const input = asRecord(controlReq.input);
    const description = firstDistinct([
      asNonEmptyString(controlReq.description),
      asNonEmptyString(controlReq.reason),
      asNonEmptyString(controlReq.summary),
    ]);
    if (toolName && input) return { toolName, input, description };
  }
  const directName = asNonEmptyString(parsed.tool_name) ?? asNonEmptyString(parsed.name);
  const directInput = asRecord(parsed.input);
  const directDescription = firstDistinct([
    asNonEmptyString(parsed.description),
    asNonEmptyString(parsed.reason),
    asNonEmptyString(parsed.summary),
  ]);
  if (directName && directInput) return { toolName: directName, input: directInput, description: directDescription };
  return null;
}

function extractFilesFromInput(input: JsonRecord, cwd: string): string[] {
  const files: string[] = [];
  const push = (candidate: unknown) => {
    const text = asNonEmptyString(candidate);
    if (!text) return;
    const display = shortPath(text, cwd || null);
    if (!files.includes(display)) files.push(display);
  };
  push(input.file_path);
  push(input.notebook_path);
  push(input.path);
  if (Array.isArray(input.changes)) {
    for (const entry of input.changes) {
      if (typeof entry === "string") {
        push(entry);
      } else {
        const record = asRecord(entry);
        if (record) push(record.path ?? record.file_path);
      }
    }
  } else {
    const changesMap = asRecord(input.changes);
    if (changesMap) {
      for (const pathKey of Object.keys(changesMap)) {
        push(pathKey);
      }
    }
  }
  if (Array.isArray(input.files)) {
    for (const entry of input.files) {
      if (typeof entry === "string") push(entry);
      else {
        const record = asRecord(entry);
        if (record) push(record.path ?? record.file_path);
      }
    }
  }
  return files;
}

function parseUnifiedDiffHunks(diffText: string): DecisionHunk[] {
  const rawLines = diffText.replace(/\r\n/g, "\n").split("\n");
  if (rawLines.length > 1 && rawLines[rawLines.length - 1] === "") rawLines.pop();
  const hunks: DecisionHunk[] = [];
  let current: { oldStart: number; oldLines: number; newStart: number; newLines: number; lines: string[] } | null = null;
  const flush = () => {
    if (current && current.lines.length > 0) hunks.push(current);
    current = null;
  };
  const HUNK_HEADER_RE = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;
  for (const line of rawLines) {
    const header = HUNK_HEADER_RE.exec(line);
    if (header) {
      flush();
      current = {
        oldStart: Number(header[1]),
        oldLines: header[2] !== undefined ? Number(header[2]) : 1,
        newStart: Number(header[3]),
        newLines: header[4] !== undefined ? Number(header[4]) : 1,
        lines: [],
      };
      continue;
    }
    if (
      line.startsWith("diff --git ") ||
      line.startsWith("index ") ||
      line.startsWith("--- ") ||
      line.startsWith("+++ ") ||
      line.startsWith("\\ No newline")
    ) {
      continue;
    }
    if (line.startsWith("+") || line.startsWith("-") || line.startsWith(" ")) {
      if (!current) {
        current = { oldStart: 0, oldLines: 0, newStart: 0, newLines: 0, lines: [] };
      }
      current.lines.push(line);
      if (line.startsWith("+")) current.newLines += 1;
      else if (line.startsWith("-")) current.oldLines += 1;
      else {
        current.oldLines += 1;
        current.newLines += 1;
      }
    }
  }
  flush();
  return hunks;
}

function hunksFromChangeEntry(entry: unknown): DecisionHunk[] {
  if (typeof entry === "string") {
    return parseUnifiedDiffHunks(entry);
  }
  const record = asRecord(entry);
  if (!record) return [];
  const diffText =
    asNonEmptyString(record.diff) ??
    asNonEmptyString(record.unified_diff) ??
    asNonEmptyString(record.patch);
  if (diffText) return parseUnifiedDiffHunks(diffText);
  if (typeof record.new_string === "string") {
    return hunksFromInput({ name: "Edit", input: record });
  }
  if (typeof record.content === "string") {
    return hunksFromInput({ name: "Write", input: record });
  }
  return [];
}

function extractEditHunks(toolName: string, input: JsonRecord): DecisionHunk[] {
  const primary = hunksFromInput({ name: toolName, input });
  if (primary.length > 0) return primary;
  const hunks: DecisionHunk[] = [];
  const topDiff =
    asNonEmptyString(input.diff) ??
    asNonEmptyString(input.unified_diff) ??
    asNonEmptyString(input.patch);
  if (topDiff) hunks.push(...parseUnifiedDiffHunks(topDiff));
  if (Array.isArray(input.changes)) {
    for (const entry of input.changes) {
      hunks.push(...hunksFromChangeEntry(entry));
    }
  } else {
    const changesMap = asRecord(input.changes);
    if (changesMap) {
      for (const entry of Object.values(changesMap)) {
        hunks.push(...hunksFromChangeEntry(entry));
      }
    }
  }
  return hunks;
}

function extractEditScopeNotes(input: JsonRecord): string[] {
  const notes: string[] = [];
  const hasReplaceAll =
    input.replace_all === true ||
    (Array.isArray(input.edits) &&
      input.edits.some((entry) => asRecord(entry)?.replace_all === true));
  if (hasReplaceAll) {
    notes.push("Replaces all matching occurrences in the file");
  }
  return notes;
}

function extractQuestions(rawQuestions: unknown): DecisionQuestionSummary[] {
  if (!Array.isArray(rawQuestions)) return [];
  const out: DecisionQuestionSummary[] = [];
  for (const entry of rawQuestions) {
    const q = asRecord(entry);
    if (!q) continue;
    const prompt = asNonEmptyString(q.question) ?? asNonEmptyString(q.prompt) ?? asNonEmptyString(q.header);
    if (!prompt) continue;
    const options: string[] = [];
    if (Array.isArray(q.options)) {
      for (const option of q.options) {
        if (typeof option === "string" && option.trim()) {
          options.push(option.trim());
        } else {
          const opt = asRecord(option);
          const label = opt ? asNonEmptyString(opt.label) : null;
          if (label) options.push(label);
        }
      }
    }
    out.push({ prompt, options });
  }
  return out;
}

function firstDistinct(candidates: Array<string | null>, avoid?: string | null): string | null {
  for (const candidate of candidates) {
    if (candidate && candidate !== avoid) return candidate;
  }
  return null;
}

/** True once the request's `expires_at` (epoch seconds) has been reached. */
export function isDecisionExpired(item: Pick<AgentDecision, "expires_at">, nowMs: number): boolean {
  return nowMs >= item.expires_at * 1000;
}

/** Extracts a structured, human-readable summary from an `AgentDecision` record. */
export function presentDecision(
  item: Pick<AgentDecision, "kind" | "payload" | "cwd" | "reason">,
): DecisionPresentation {
  const defaultHeadline = item.kind === "permission" ? "Permission request" : "Question";
  const base: Omit<DecisionPresentation, "category" | "headline" | "malformed"> = {
    description: null,
    command: null,
    files: [],
    hunks: [],
    scopeNotes: [],
    questions: [],
  };

  let parsedRaw: unknown;
  try {
    parsedRaw = JSON.parse(item.payload);
  } catch {
    return {
      ...base,
      category: "malformed",
      headline: defaultHeadline,
      description: "Couldn't parse the raw request payload. Inspect the raw payload below before deciding.",
      malformed: true,
    };
  }

  const parsed = asRecord(parsedRaw);
  if (!parsed) {
    return {
      ...base,
      category: "malformed",
      headline: defaultHeadline,
      description: "Raw request payload is not a structured object. Inspect the raw payload below before deciding.",
      malformed: true,
    };
  }

  const params = asRecord(parsed.params) ?? parsed;
  const method = asNonEmptyString(parsed.method);
  const envelope = extractToolEnvelope(parsed);

  // 1. Question requests (Codex requestUserInput, AskUserQuestion, or plain question objects)
  if (
    item.kind === "question" ||
    method === "item/tool/requestUserInput" ||
    envelope?.toolName === "AskUserQuestion"
  ) {
    const rawQuestions =
      params.questions ??
      envelope?.input.questions ??
      parsed.questions;
    const questions = extractQuestions(rawQuestions);
    if (questions.length > 0) {
      const headline =
        questions.length === 1
          ? questions[0].prompt
          : `${questions.length} questions from agent`;
      const description = firstDistinct(
        [asNonEmptyString(params.description), asNonEmptyString(params.reason), asNonEmptyString(item.reason)],
        headline,
      );
      return {
        ...base,
        category: "question",
        headline,
        description,
        questions,
        malformed: false,
      };
    }

    const singlePrompt = firstDistinct([
      asNonEmptyString(params.question),
      asNonEmptyString(params.prompt),
      asNonEmptyString(params.message),
      asNonEmptyString(parsed.question),
      asNonEmptyString(parsed.prompt),
    ]);
    if (singlePrompt) {
      return {
        ...base,
        category: "question",
        headline: singlePrompt,
        description: firstDistinct(
          [asNonEmptyString(params.description), asNonEmptyString(params.reason), asNonEmptyString(item.reason)],
          singlePrompt,
        ),
        questions: [{ prompt: singlePrompt, options: [] }],
        malformed: false,
      };
    }
  }

  // 2. Claude/Mavi tool envelope (Bash, Edit/MultiEdit/Write/NotebookEdit, or other tools)
  if (envelope) {
    const { toolName, input, description: envelopeDescription } = envelope;
    if (toolName === "Bash") {
      const command = formatCommand(input.command);
      const description = firstDistinct([
        asNonEmptyString(input.description),
        asNonEmptyString(input.summary),
        asNonEmptyString(input.reason),
        envelopeDescription,
        asNonEmptyString(item.reason),
      ]);
      return {
        ...base,
        category: "command",
        headline: "Run command",
        description,
        command,
        malformed: false,
      };
    }

    if (isEditTool(toolName)) {
      const files = extractFilesFromInput(input, item.cwd);
      const hunks = extractEditHunks(toolName, input);
      const scopeNotes = extractEditScopeNotes(input);
      const verb = toolName === "Write" ? "Write" : "Edit";
      const headline = files.length === 1
        ? `${verb} ${files[0]}`
        : files.length > 1
          ? `${verb} ${files.length} files`
          : `${verb} file`;
      const description = firstDistinct([
        asNonEmptyString(input.description),
        asNonEmptyString(input.summary),
        asNonEmptyString(input.reason),
        envelopeDescription,
        asNonEmptyString(item.reason),
      ]);
      return {
        ...base,
        category: "edit",
        headline,
        description,
        files,
        hunks,
        scopeNotes,
        malformed: false,
      };
    }

    const files = extractFilesFromInput(input, item.cwd);
    const target = firstDistinct([
      asNonEmptyString(input.url),
      asNonEmptyString(input.pattern),
      asNonEmptyString(input.query),
      files[0] ?? null,
    ]);
    const description = firstDistinct(
      [
        asNonEmptyString(input.description),
        asNonEmptyString(input.summary),
        asNonEmptyString(input.reason),
        envelopeDescription,
        asNonEmptyString(item.reason),
      ],
      target,
    );
    return {
      ...base,
      category: "tool",
      headline: target ? `Use ${toolName}: ${target}` : `Use ${toolName}`,
      description,
      files,
      malformed: false,
    };
  }

  // 3. Command execution (direct `{ command }` or Codex `item/commandExecution/requestApproval`)
  const directCommand = formatCommand(params.command ?? parsed.command);
  if (directCommand || method === "item/commandExecution/requestApproval") {
    const description = firstDistinct([
      asNonEmptyString(params.description),
      asNonEmptyString(params.reason),
      asNonEmptyString(params.summary),
      asNonEmptyString(item.reason),
    ]);
    return {
      ...base,
      category: "command",
      headline: "Run command",
      description,
      command: directCommand,
      malformed: false,
    };
  }

  // 4. File edit / patch approval (Codex `item/fileChange/requestApproval` or direct edit fields)
  const files = extractFilesFromInput(params, item.cwd);
  const isEditPayload =
    method === "item/fileChange/requestApproval" ||
    method === "applyPatchApproval" ||
    files.length > 0 ||
    typeof params.new_string === "string" ||
    typeof params.content === "string" ||
    typeof params.diff === "string" ||
    typeof params.unified_diff === "string" ||
    typeof params.patch === "string";
  if (isEditPayload) {
    const toolName =
      Array.isArray(params.edits)
        ? "MultiEdit"
        : typeof params.new_string === "string"
          ? "Edit"
          : typeof params.content === "string"
            ? "Write"
            : "Edit";
    const hunks = extractEditHunks(toolName, params);
    const scopeNotes = extractEditScopeNotes(params);
    const headline = files.length === 1
      ? `Edit ${files[0]}`
      : files.length > 1
        ? `Edit ${files.length} files`
        : "Edit files";
    const description = firstDistinct([
      asNonEmptyString(params.description),
      asNonEmptyString(params.reason),
      asNonEmptyString(params.summary),
      asNonEmptyString(item.reason),
    ]);
    return {
      ...base,
      category: "edit",
      headline,
      description,
      files,
      hunks,
      scopeNotes,
      malformed: false,
    };
  }

  // 5. Generic structured fallback
  const fallbackHeadline =
    firstDistinct([
      asNonEmptyString(params.summary),
      asNonEmptyString(params.description),
      asNonEmptyString(params.reason),
      method,
    ]) ?? defaultHeadline;
  const fallbackDescription = firstDistinct(
    [asNonEmptyString(params.reason), asNonEmptyString(params.description), asNonEmptyString(item.reason)],
    fallbackHeadline,
  );
  return {
    ...base,
    category: "generic",
    headline: fallbackHeadline,
    description: fallbackDescription,
    malformed: false,
  };
}
