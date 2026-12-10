/**
 * Parses a validated `AgentDecision.payload` JSON string into a human-readable
 * preview (command, tool summary, question summary, or pretty-printed JSON)
 * while preserving the exact original `raw` string for auditability and
 * SHA-256 `payload_digest` attestation.
 */

export interface FormattedDecisionPayload {
  /** High-level presentation kind for the approval card body. */
  readonly kind: "command" | "tool" | "question" | "json";
  /** Short title for the card header (e.g. "Run a command?", "Use Edit?", "Question"). */
  readonly title: string;
  /** Optional secondary description or subtitle shown above the payload body. */
  readonly description: string | null;
  /** Extracted command string when `kind === "command"`. */
  readonly command: string | null;
  /** Extracted tool or method label when available. */
  readonly toolName: string | null;
  /** Pretty-printed JSON preview for structured tool/generic payloads. */
  readonly prettyJson: string;
  /** Text copied when the user clicks the card's copy button. */
  readonly copyText: string;
  /** Exact unmodified payload string for the collapsed audit disclosure. */
  readonly raw: string;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function nonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

function commandFromValue(value: unknown): string | null {
  const direct = nonEmptyString(value);
  if (direct) return direct;
  if (Array.isArray(value) && value.length > 0 && value.every((part) => typeof part === "string")) {
    const joined = value.map((part) => part.trim()).filter(Boolean).join(" ");
    return joined || null;
  }
  return null;
}

function extractCommand(obj: Record<string, unknown>): string | null {
  const params = asRecord(obj.params);
  const input = asRecord(obj.input) ?? asRecord(params?.input);
  const candidates: unknown[] = [
    obj.command,
    obj.cmd,
    obj.argv,
    params?.command,
    params?.cmd,
    params?.argv,
    input?.command,
    input?.cmd,
    input?.argv,
  ];
  for (const candidate of candidates) {
    const cmd = commandFromValue(candidate);
    if (cmd) return cmd;
  }
  return null;
}

function extractToolName(obj: Record<string, unknown>): string | null {
  const params = asRecord(obj.params);
  const candidates: unknown[] = [
    obj.tool_name,
    obj.toolName,
    obj.tool,
    obj.name,
    params?.tool_name,
    params?.toolName,
    params?.tool,
    params?.name,
    obj.method,
  ];
  for (const candidate of candidates) {
    const label = nonEmptyString(candidate);
    if (label) return label;
  }
  return null;
}

function extractDescription(obj: Record<string, unknown>): string | null {
  const params = asRecord(obj.params);
  const input = asRecord(obj.input) ?? asRecord(params?.input);
  const candidates: unknown[] = [
    obj.description,
    obj.reason,
    obj.summary,
    params?.description,
    params?.reason,
    input?.description,
  ];
  for (const candidate of candidates) {
    const text = nonEmptyString(candidate);
    if (text) return text;
  }
  return null;
}

function extractQuestionSummary(obj: Record<string, unknown>): string | null {
  const direct = nonEmptyString(obj.question) ?? nonEmptyString(obj.prompt);
  if (direct) return direct;
  const params = asRecord(obj.params);
  if (params && Array.isArray(params.questions)) {
    const prompts = params.questions
      .map((entry) => nonEmptyString(asRecord(entry)?.question))
      .filter((q): q is string => q !== null);
    if (prompts.length > 0) return prompts.join(" · ");
  }
  return null;
}

export function formatDecisionPayload(
  rawPayload: string,
  decisionKind: "permission" | "question" = "permission",
): FormattedDecisionPayload {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawPayload);
  } catch {
    return {
      kind: "json",
      title: decisionKind === "question" ? "Question" : "Permission request",
      description: null,
      command: null,
      toolName: null,
      prettyJson: rawPayload,
      copyText: rawPayload,
      raw: rawPayload,
    };
  }

  const prettyJson = JSON.stringify(parsed, null, 2);
  const obj = asRecord(parsed);
  if (!obj) {
    return {
      kind: "json",
      title: decisionKind === "question" ? "Question" : "Permission request",
      description: null,
      command: null,
      toolName: null,
      prettyJson,
      copyText: prettyJson,
      raw: rawPayload,
    };
  }

  if (decisionKind === "question") {
    const summary = extractQuestionSummary(obj);
    return {
      kind: "question",
      title: "Question",
      description: summary,
      command: null,
      toolName: extractToolName(obj),
      prettyJson,
      copyText: summary ?? prettyJson,
      raw: rawPayload,
    };
  }

  const command = extractCommand(obj);
  const toolName = extractToolName(obj);
  const description = extractDescription(obj);

  if (command) {
    return {
      kind: "command",
      title: "Run a command?",
      description,
      command,
      toolName,
      prettyJson,
      copyText: command,
      raw: rawPayload,
    };
  }

  if (toolName) {
    return {
      kind: "tool",
      title: `Use ${toolName}?`,
      description,
      command: null,
      toolName,
      prettyJson,
      copyText: prettyJson,
      raw: rawPayload,
    };
  }

  return {
    kind: "json",
    title: "Permission request",
    description,
    command: null,
    toolName: null,
    prettyJson,
    copyText: prettyJson,
    raw: rawPayload,
  };
}
