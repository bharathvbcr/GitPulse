// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A bounded JSON reader that keeps positions.
 *
 * `JSON.parse` gives no line for an error, drops the tree up to it, rounds
 * large integers and rejects comments. This reads JSON, JSON with comments and
 * JSON Lines into one flat pre-order list, which is also what a virtualized
 * tree needs: a collapsed node is skipped by jumping to its `next`.
 */

export type JsonKind = "object" | "array" | "string" | "number" | "boolean" | "null" | "lines";

export interface JsonNode {
  kind: JsonKind;
  /** Property name, array index, or null for the root. */
  key: string | number | null;
  /** Index of the parent, -1 for the root. */
  parent: number;
  depth: number;
  /** Source range of the value. */
  start: number;
  end: number;
  childCount: number;
  /** Index just past this node's last descendant. */
  next: number;
}

export interface JsonProblem {
  message: string;
  /** 1-based. */
  line: number;
  column: number;
}

export interface JsonDocument {
  text: string;
  nodes: JsonNode[];
  /** The first problems; `problemCount` counts them all. */
  problems: JsonProblem[];
  problemCount: number;
  /** Reading stopped at `MAX_JSON_NODES`: later values are missing. */
  truncated: boolean;
  /** Reading JSON Lines stopped at `MAX_JSON_BAD_LINES`: `truncated` says later lines are missing. */
  tooManyBadLines: boolean;
  /** Comments or trailing commas: a strict parser would refuse this. */
  relaxed: boolean;
}

export const MAX_JSON_NODES = 200_000;
export const MAX_JSON_DEPTH = 500;
export const MAX_JSON_PROBLEMS = 50;
/** A file of lines that are not JSON adds no node, so the node limit never ends it. */
export const MAX_JSON_BAD_LINES = 1_000;
/** Small documents open fully expanded; larger ones show their first two levels. */
const EXPAND_ALL_BELOW = 300;

class JsonError extends Error {
  constructor(
    message: string,
    readonly at: number,
  ) {
    super(message);
  }
}
/** Not a problem with the file: the reader has all it will hold. */
class NodeLimit extends Error {}

export function positionOf(text: string, offset: number): { line: number; column: number } {
  const at = Math.max(0, Math.min(offset, text.length));
  let line = 1;
  let lineStart = 0;
  for (let i = text.indexOf("\n"); i !== -1 && i < at; i = text.indexOf("\n", i + 1)) {
    line += 1;
    lineStart = i + 1;
  }
  return { line, column: at - lineStart + 1 };
}

const NUMBER = /-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/y;
const WORD = /[A-Za-z_$][\w$]*/y;
const LITERALS: Readonly<Record<string, JsonKind>> = { true: "boolean", false: "boolean", null: "null" };

function isContainer(kind: JsonKind): boolean {
  return kind === "object" || kind === "array" || kind === "lines";
}

/** Reads one value from `[from, to)`, appending to `nodes`. Iterative: nesting must not overflow the stack. */
function readValue(
  document: JsonDocument,
  from: number,
  to: number,
  rootKey: number | null,
  rootParent: number,
  maxNodes: number,
): void {
  const { text, nodes } = document;
  let at = from;
  const open: number[] = [];
  const baseDepth = rootParent < 0 ? 0 : nodes[rootParent].depth + 1;

  const space = () => {
    for (;;) {
      while (at < to && " \t\r\n\ufeff".includes(text[at])) at += 1;
      if (text[at] !== "/" || at >= to) return;
      if (text[at + 1] === "/") {
        const end = text.indexOf("\n", at);
        at = end === -1 || end > to ? to : end;
      } else if (text[at + 1] === "*") {
        // Only up to the value's end: in JSON Lines that is the line's, and a
        // search to the file's end for every line freezes the window.
        const end = text.slice(at + 2, to).indexOf("*/");
        if (end === -1) throw new JsonError("This comment is never closed", at);
        at += 2 + end + 2;
      } else throw new JsonError('Unexpected "/"', at);
      document.relaxed = true;
    }
  };
  const string = (): string => {
    const start = at;
    at += 1;
    while (at < to && text[at] !== '"') {
      if (text[at] === "\n") break;
      at += text[at] === "\\" ? 2 : 1;
    }
    if (at >= to || text[at] !== '"') {
      at = Math.min(at, to);
      throw new JsonError("This string is never closed", start);
    }
    at += 1;
    try {
      return JSON.parse(text.slice(start, at)) as string;
    } catch {
      throw new JsonError("This string has an invalid escape or control character", start);
    }
  };
  const value = (key: string | number | null) => {
    if (nodes.length >= maxNodes) throw new NodeLimit();
    if (at >= to) throw new JsonError("A value is missing at the end", to);
    const start = at;
    const char = text[at];
    let kind: JsonKind;
    if (char === "{" || char === "[") {
      if (open.length >= MAX_JSON_DEPTH) {
        throw new JsonError(`Nested more than ${MAX_JSON_DEPTH} levels deep`, at);
      }
      kind = char === "{" ? "object" : "array";
      at += 1;
    } else if (char === '"') {
      string();
      kind = "string";
    } else {
      NUMBER.lastIndex = at;
      WORD.lastIndex = at;
      const number = NUMBER.exec(text)?.[0];
      const word = WORD.exec(text)?.[0];
      if (number) {
        at += number.length;
        if (/[\w.]/.test(text[at] ?? "") && at < to) throw new JsonError("This is not a valid number", start);
        kind = "number";
      } else if (word && Object.prototype.hasOwnProperty.call(LITERALS, word)) {
        at += word.length;
        kind = LITERALS[word];
      } else {
        throw new JsonError(`Expected a value, found "${word?.slice(0, 40) ?? char}"`, start);
      }
    }
    const parent = open.length ? open[open.length - 1] : rootParent;
    const index = nodes.length;
    nodes.push({
      kind,
      key,
      parent,
      depth: baseDepth + open.length,
      start,
      end: at,
      childCount: 0,
      next: index + 1,
    });
    if (parent >= 0) nodes[parent].childCount += 1;
    if (kind === "object" || kind === "array") open.push(index);
  };
  const finish = () => {
    // Also run on an error, so the part that was read is still a whole tree.
    while (open.length) {
      const node = nodes[open.pop()!];
      node.end = Math.min(at, to);
      node.next = nodes.length;
    }
  };

  try {
    space();
    value(rootKey);
    while (open.length) {
      const index = open[open.length - 1];
      const node = nodes[index];
      const close = node.kind === "object" ? "}" : "]";
      space();
      if (node.childCount > 0 && text[at] === "," && at < to) {
        at += 1;
        space();
        if (text[at] === close) document.relaxed = true;
      } else if (node.childCount > 0 && text[at] !== close) {
        throw new JsonError(
          at >= to ? `This ${node.kind} is never closed` : `Expected "," or "${close}"`,
          at >= to ? node.start : at,
        );
      }
      if (at >= to) throw new JsonError(`This ${node.kind} is never closed`, node.start);
      if (text[at] === close) {
        at += 1;
        node.end = at;
        node.next = nodes.length;
        open.pop();
        continue;
      }
      if (node.kind === "array") {
        value(node.childCount);
        continue;
      }
      if (text[at] !== '"') throw new JsonError("Expected a property name in double quotes", at);
      const key = string();
      space();
      if (at >= to || text[at] !== ":") throw new JsonError('Expected ":" after the property name', at);
      at += 1;
      space();
      value(key);
    }
    space();
    if (at < to) throw new JsonError("Unexpected text after the end of the value", at);
  } finally {
    finish();
  }
}

export function parseJsonDocument(
  text: string,
  options: { lines?: boolean; maxNodes?: number } = {},
): JsonDocument {
  const maxNodes = options.maxNodes ?? MAX_JSON_NODES;
  const document: JsonDocument = {
    text,
    nodes: [],
    problems: [],
    problemCount: 0,
    truncated: false,
    tooManyBadLines: false,
    relaxed: false,
  };
  /** False when the reader is full and should stop. */
  const attempt = (read: () => void, line?: { number: number; start: number }): boolean => {
    try {
      read();
    } catch (error) {
      if (error instanceof NodeLimit) {
        document.truncated = true;
        return false;
      }
      if (!(error instanceof JsonError)) throw error;
      document.problemCount += 1;
      if (document.problems.length < MAX_JSON_PROBLEMS) {
        // Line-by-line input knows its line; scanning from the top each time is quadratic.
        const where = line
          ? { line: line.number, column: error.at - line.start + 1 }
          : positionOf(text, error.at);
        document.problems.push({ message: error.message, ...where });
      }
    }
    return true;
  };

  if (!options.lines) {
    attempt(() => readValue(document, 0, text.length, null, -1, maxNodes));
    return document;
  }

  document.nodes.push({
    kind: "lines",
    key: null,
    parent: -1,
    depth: 0,
    start: 0,
    end: text.length,
    childCount: 0,
    next: 1,
  });
  let start = 0;
  let record = 0;
  for (let number = 1; start < text.length; number += 1) {
    const newline = text.indexOf("\n", start);
    const end = newline === -1 ? text.length : newline;
    if (text.slice(start, end).trim()) {
      const key = record;
      record += 1;
      const from = start;
      if (!attempt(() => readValue(document, from, end, key, 0, maxNodes), { number, start })) break;
      if (document.problemCount >= MAX_JSON_BAD_LINES && text.slice(end).trim()) {
        document.truncated = true;
        document.tooManyBadLines = true;
        break;
      }
    }
    start = end + 1;
  }
  document.nodes[0].next = document.nodes.length;
  return document;
}

export function isExpandable(node: JsonNode): boolean {
  return isContainer(node.kind) && node.childCount > 0;
}

/** Node indexes to draw, in order, leaving out what sits under a collapsed node. */
export function visibleJsonNodes(document: JsonDocument, collapsed: ReadonlySet<number>): number[] {
  const rows: number[] = [];
  for (let i = 0; i < document.nodes.length; ) {
    rows.push(i);
    i = collapsed.has(i) ? document.nodes[i].next : i + 1;
  }
  return rows;
}

/** Every expandable node except the root, which stays open. */
export function collapseAll(document: JsonDocument): Set<number> {
  const all = new Set<number>();
  document.nodes.forEach((node, i) => {
    if (i > 0 && isExpandable(node)) all.add(i);
  });
  return all;
}

export function initialCollapsed(document: JsonDocument): Set<number> {
  const collapsed = new Set<number>();
  if (document.nodes.length <= EXPAND_ALL_BELOW) return collapsed;
  document.nodes.forEach((node, i) => {
    if (node.depth >= 2 && isExpandable(node)) collapsed.add(i);
  });
  return collapsed;
}

/** Child containers by key; everything else keeps no folding state. */
function childContainers(document: JsonDocument, index: number): Map<string | number, number> {
  const children = new Map<string | number, number>();
  for (let i = index + 1; i < document.nodes[index].next; i = document.nodes[i].next) {
    const node = document.nodes[i];
    if (isExpandable(node) && node.key !== null) children.set(node.key, i);
  }
  return children;
}

/** Folding carried from one parse to the next by key path, so an edit does not reopen the tree. */
export function carryCollapsed(
  before: JsonDocument,
  collapsed: ReadonlySet<number>,
  after: JsonDocument,
): Set<number> {
  const carried = new Set<number>();
  if (!before.nodes.length || !after.nodes.length) return initialCollapsed(after);
  const pairs: [number, number][] = [[0, 0]];
  while (pairs.length) {
    const [old, now] = pairs.pop()!;
    if (collapsed.has(old) && isExpandable(after.nodes[now])) carried.add(now);
    const olds = childContainers(before, old);
    if (!olds.size) continue;
    for (const [key, index] of childContainers(after, now)) {
      const match = olds.get(key);
      if (match !== undefined) pairs.push([match, index]);
    }
  }
  return carried;
}

/** `$.scripts["test:unit"][0]`: the JSONPath of a node. */
export function jsonPath(document: JsonDocument, index: number): string {
  const parts: string[] = [];
  for (let i = index; i > 0; i = document.nodes[i].parent) {
    const { key } = document.nodes[i];
    if (typeof key === "number") parts.push(`[${key}]`);
    else if (key !== null && /^[A-Za-z_$][\w$]*$/.test(key)) parts.push(`.${key}`);
    else parts.push(`[${JSON.stringify(key)}]`);
  }
  return `$${parts.reverse().join("")}`;
}

/** What "Copy value" copies: a string's text, anything else exactly as written. */
export function jsonValueText(document: JsonDocument, index: number): string {
  const node = document.nodes[index];
  const raw = document.text.slice(node.start, node.end);
  if (node.kind !== "string") return raw;
  try {
    return JSON.parse(raw) as string;
  } catch {
    return raw;
  }
}

/** One line for a row: a leaf as written, a container by its size. */
export function jsonRowSummary(document: JsonDocument, index: number, maxChars = 300): string {
  const node = document.nodes[index];
  const count = node.childCount.toLocaleString();
  switch (node.kind) {
    case "object":
      return node.childCount ? `{ ${count} ${node.childCount === 1 ? "property" : "properties"} }` : "{}";
    case "array":
      return node.childCount ? `[ ${count} ${node.childCount === 1 ? "item" : "items"} ]` : "[]";
    case "lines":
      return `${count} ${node.childCount === 1 ? "record" : "records"}`;
    default: {
      const length = node.end - node.start;
      const shown = document.text.slice(node.start, node.start + Math.min(length, maxChars));
      return length > maxChars ? `${shown}… (${length.toLocaleString()} characters)` : shown;
    }
  }
}
