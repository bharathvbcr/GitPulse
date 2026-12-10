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
import type { MaviHunk } from "../mavi/types";
import type { AgentDecision } from "./client";

export type DecisionCategory = "command" | "edit" | "tool" | "question" | "generic" | "malformed";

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
  /** Proposed diff hunks extracted from Edit/MultiEdit/Write/NotebookEdit inputs. */
  readonly hunks: readonly MaviHunk[];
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

function formatCommand(value: unknown): string | null {
  const direct = asNonEmptyString(value);
  if (direct) return direct;
  if (Array.isArray(value)) {
    const parts = value.filter((part): part is string => typeof part === "string" && part.length > 0);
    if (parts.length > 0) return parts.join(" ");
  }
  return null;
}

function extractToolEnvelope(parsed: JsonRecord): { toolName: string; input: JsonRecord } | null {
  const controlReq = asRecord(parsed.request);
  if (controlReq) {
    const toolName = asNonEmptyString(controlReq.tool_name) ?? asNonEmptyString(controlReq.name);
    const input = asRecord(controlReq.input);
    if (toolName && input) return { toolName, input };
  }
  const directName = asNonEmptyString(parsed.tool_name) ?? asNonEmptyString(parsed.name);
  const directInput = asRecord(parsed.input);
  if (directName && directInput) return { toolName: directName, input: directInput };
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
      const record = asRecord(entry);
      if (record) push(record.path ?? record.file_path);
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
    const { toolName, input } = envelope;
    if (toolName === "Bash") {
      const command = formatCommand(input.command);
      const description = firstDistinct([
        asNonEmptyString(input.description),
        asNonEmptyString(input.summary),
        asNonEmptyString(input.reason),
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
      const hunks = hunksFromInput({ name: toolName, input });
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
        asNonEmptyString(item.reason),
      ]);
      return {
        ...base,
        category: "edit",
        headline,
        description,
        files,
        hunks,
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
      [asNonEmptyString(input.description), asNonEmptyString(input.summary), asNonEmptyString(input.reason), asNonEmptyString(item.reason)],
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
    typeof params.content === "string";
  if (isEditPayload) {
    const toolName =
      Array.isArray(params.edits)
        ? "MultiEdit"
        : typeof params.new_string === "string"
          ? "Edit"
          : typeof params.content === "string"
            ? "Write"
            : "Edit";
    const hunks = hunksFromInput({ name: toolName, input: params });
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
