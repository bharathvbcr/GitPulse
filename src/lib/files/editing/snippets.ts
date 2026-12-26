// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * VS Code snippet bodies: parsed, expanded into text, and walked by tab stop.
 *
 * Supported: `$1`, `${1:default}` with nesting, `${1|a,b|}`, `$0`, repeated
 * stops, and the variables below. A transform (`${1/re/x/}`) is read and
 * dropped: the text it would have changed is inserted as it is. Snippets come
 * from extensions, so nesting and expanded size are bounded.
 */

import type { TextChange } from "./textEdit";

type Node =
  | { kind: "text"; text: string }
  | { kind: "stop"; index: number; children: Node[] | null; choices: string[] | null }
  | { kind: "variable"; name: string; fallback: Node[] | null };

export const MAX_SNIPPET_CHARS = 100_000;
/** Stops that name the next one twice double the work per level and write nothing. */
const MAX_SNIPPET_STEPS = 10_000;
const MAX_NESTING = 32;

/** Parses a body. Anything malformed is text, as in VS Code; it never throws. */
export function parseSnippet(source: string): Node[] {
  let pos = 0;
  // Set once a scan has run off the end: the next one would too, and a body of
  // nothing but openings must not cost a scan each.
  let unclosed = false;

  function parse(until: string, depth: number): Node[] {
    const nodes: Node[] = [];
    let literal = "";
    const flush = () => {
      if (literal) nodes.push({ kind: "text", text: literal });
      literal = "";
    };
    while (pos < source.length) {
      const char = source[pos];
      if (char === "\\" && /[$}\\]/.test(source[pos + 1] ?? "")) {
        literal += source[pos + 1];
        pos += 2;
        continue;
      }
      if (until && char === until) break;
      if (char === "$") {
        const start = pos;
        const node = depth < MAX_NESTING ? parseDollar(depth) : null;
        if (node) {
          flush();
          nodes.push(...node);
          continue;
        }
        pos = start;
      }
      literal += char;
      pos += 1;
    }
    flush();
    return nodes;
  }

  /** At a `$`. Null when what follows is not a stop or a variable. */
  function parseDollar(depth: number): Node[] | null {
    const start = pos;
    const plain = /^\$(?:(\d{1,6})|([A-Za-z_]\w*))/.exec(source.slice(pos, pos + 128));
    if (plain) {
      pos += plain[0].length;
      return [
        plain[1] !== undefined
          ? { kind: "stop", index: Number(plain[1]), children: null, choices: null }
          : { kind: "variable", name: plain[2], fallback: null },
      ];
    }
    const braced = /^\$\{(?:(\d{1,6})|([A-Za-z_]\w*))/.exec(source.slice(pos, pos + 128));
    if (!braced) return null;
    pos += braced[0].length;
    const make = (children: Node[] | null, choices: string[] | null = null): Node[] => [
      braced[1] !== undefined
        ? { kind: "stop", index: Number(braced[1]), children, choices }
        : { kind: "variable", name: braced[2], fallback: children },
    ];
    const next = source[pos];
    if (next === "}") {
      pos += 1;
      return make(null);
    }
    if (next === ":") {
      pos += 1;
      const opening = source.slice(start, pos);
      const children = parse("}", depth + 1);
      // Never closed: the opening is text and what was read after it stands.
      // Reading it again would double the work at every level of nesting.
      if (source[pos] !== "}") return [{ kind: "text", text: opening }, ...children];
      pos += 1;
      return make(children);
    }
    if (next === "|" && braced[1] !== undefined) {
      pos += 1;
      const choices = parseChoices();
      return choices ? make([{ kind: "text", text: choices[0] }], choices) : null;
    }
    if (next === "/") return skipTransform() ? make(null) : null;
    return null;
  }

  function parseChoices(): string[] | null {
    if (unclosed) return null;
    const choices: string[] = [];
    let current = "";
    while (pos < source.length) {
      const char = source[pos];
      if (char === "\\" && /[,|\\]/.test(source[pos + 1] ?? "")) {
        current += source[pos + 1];
        pos += 2;
        continue;
      }
      pos += 1;
      if (char === ",") {
        choices.push(current);
        current = "";
      } else if (char === "|") {
        choices.push(current);
        if (source[pos] !== "}") return null;
        pos += 1;
        return choices;
      } else current += char;
    }
    unclosed = true;
    return null;
  }

  /** Past `/regex/format/options}`, minding escapes and the format's own `${1:/upcase}`. */
  function skipTransform(): boolean {
    if (unclosed) return false;
    let slashes = 0;
    let depth = 0;
    while (pos < source.length) {
      const char = source[pos];
      if (char === "\\") {
        pos += 2;
        continue;
      }
      // Braces in the regex part are its quantifiers and are not nesting.
      if (slashes === 2 && char === "$" && source[pos + 1] === "{") {
        depth += 1;
        pos += 2;
        continue;
      }
      if (char === "/" && depth === 0) slashes += 1;
      if (char === "}" && slashes >= 2) {
        if (depth === 0) {
          pos += 1;
          return slashes === 3;
        }
        depth -= 1;
      }
      pos += 1;
    }
    unclosed = true;
    return false;
  }

  return parse("", 0);
}

export interface SnippetContext {
  /** Repository-relative or absolute path of the file. */
  filePath: string;
  workspaceName?: string;
  selectedText?: string;
  currentLine?: string;
  currentWord?: string;
  /** Zero-based. */
  lineIndex?: number;
  lineComment?: string | null;
  blockComment?: readonly [string, string] | null;
  /** Leading whitespace of the line the snippet lands on. */
  indentation?: string;
  /** What a tab in the body becomes. */
  indentUnit?: string;
  now?: Date;
  random?: () => number;
}

/** A known variable's value (possibly empty), or undefined for one VS Code does not have either. */
export function snippetVariable(name: string, context: SnippetContext): string | undefined {
  const path = context.filePath;
  const file = path.slice(path.lastIndexOf("/") + 1);
  const now = context.now ?? new Date();
  const random = context.random ?? Math.random;
  const two = (value: number) => String(value).padStart(2, "0");
  const digits = (radix: number) => Array.from({ length: 6 }, () => Math.floor(random() * radix).toString(radix)).join("");
  switch (name) {
    case "TM_FILENAME": return file;
    case "TM_FILENAME_BASE": return file.lastIndexOf(".") > 0 ? file.slice(0, file.lastIndexOf(".")) : file;
    case "TM_DIRECTORY": return path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : ".";
    case "TM_FILEPATH":
    case "RELATIVE_FILEPATH": return path;
    case "TM_SELECTED_TEXT":
    case "SELECTION": return context.selectedText ?? "";
    case "TM_CURRENT_LINE": return context.currentLine ?? "";
    case "TM_CURRENT_WORD": return context.currentWord ?? "";
    case "TM_LINE_INDEX": return String(context.lineIndex ?? 0);
    case "TM_LINE_NUMBER": return String((context.lineIndex ?? 0) + 1);
    case "CURSOR_INDEX": return "0";
    case "CURSOR_NUMBER": return "1";
    case "WORKSPACE_NAME": return context.workspaceName ?? "";
    // The clipboard is not read behind a person's back, and a folder path is not known here.
    case "CLIPBOARD":
    case "WORKSPACE_FOLDER": return "";
    case "LINE_COMMENT": return context.lineComment ?? "";
    case "BLOCK_COMMENT_START": return context.blockComment?.[0] ?? "";
    case "BLOCK_COMMENT_END": return context.blockComment?.[1] ?? "";
    case "CURRENT_YEAR": return String(now.getFullYear());
    case "CURRENT_YEAR_SHORT": return two(now.getFullYear() % 100);
    case "CURRENT_MONTH": return two(now.getMonth() + 1);
    case "CURRENT_MONTH_NAME": return now.toLocaleDateString("en-US", { month: "long" });
    case "CURRENT_MONTH_NAME_SHORT": return now.toLocaleDateString("en-US", { month: "short" });
    case "CURRENT_DATE": return two(now.getDate());
    case "CURRENT_DAY_NAME": return now.toLocaleDateString("en-US", { weekday: "long" });
    case "CURRENT_DAY_NAME_SHORT": return now.toLocaleDateString("en-US", { weekday: "short" });
    case "CURRENT_HOUR": return two(now.getHours());
    case "CURRENT_MINUTE": return two(now.getMinutes());
    case "CURRENT_SECOND": return two(now.getSeconds());
    case "CURRENT_SECONDS_UNIX": return String(Math.floor(now.getTime() / 1000));
    case "CURRENT_TIMEZONE_OFFSET": {
      const minutes = -now.getTimezoneOffset();
      const size = Math.abs(minutes);
      return `${minutes < 0 ? "-" : "+"}${two(Math.floor(size / 60))}:${two(size % 60)}`;
    }
    case "RANDOM": return digits(10);
    case "RANDOM_HEX": return digits(16);
    case "UUID": {
      const hex = Array.from({ length: 32 }, (_, i) =>
        i === 12 ? "4" : (i === 16 ? 8 + Math.floor(random() * 4) : Math.floor(random() * 16)).toString(16),
      ).join("");
      return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
    }
    default: return undefined;
  }
}

export interface StopRange {
  from: number;
  to: number;
  /** Order written, which decides who moves when two empty stops share an offset. */
  seq: number;
  /** `seq` of every stop this one sits inside. */
  inside: readonly number[];
}

export interface SnippetStop {
  index: number;
  /** The first is the one typed in; the rest repeat it. */
  ranges: StopRange[];
  choices: readonly string[] | null;
}

export interface ExpandedSnippet {
  text: string;
  /** In the order Tab visits them; the last is `$0`. Offsets are into `text`. */
  stops: SnippetStop[];
}

class TooLong extends Error {}

/** Null when the body expands past `MAX_SNIPPET_CHARS` or `MAX_SNIPPET_STEPS`. */
export function expandSnippet(body: string, context: SnippetContext): ExpandedSnippet | null {
  if (body.length > MAX_SNIPPET_CHARS) return null;
  const nodes = parseSnippet(body.replace(/\r\n?/g, "\n"));
  const definitions = new Map<number, { children: Node[]; choices: string[] | null }>();
  const variables = new Map<string, string | undefined>();
  const collect = (list: Node[]) => {
    for (const node of list) {
      if (node.kind === "stop") {
        if (node.children && !definitions.has(node.index)) {
          definitions.set(node.index, { children: node.children, choices: node.choices });
        }
        if (node.children) collect(node.children);
      } else if (node.kind === "variable" && node.fallback) collect(node.fallback);
    }
  };
  collect(nodes);

  const lookup = (name: string) => {
    // One value per expansion: `$UUID` twice in a body is one id, as a reader expects.
    if (!variables.has(name)) variables.set(name, snippetVariable(name, context));
    return variables.get(name);
  };
  const laidOut = (text: string) => {
    let out = text;
    if (context.indentUnit !== undefined && context.indentUnit !== "\t") out = out.replace(/\t/g, context.indentUnit);
    return context.indentation ? out.replace(/\n/g, `\n${context.indentation}`) : out;
  };

  let out = "";
  let seq = 0;
  let steps = 0;
  const ranges = new Map<number, { range: StopRange; defines: boolean }[]>();
  const add = (text: string) => {
    if (out.length + text.length > MAX_SNIPPET_CHARS) throw new TooLong();
    out += text;
  };

  // `open` holds the stops being written, so one that names itself stays empty.
  const emit = (list: Node[], open: readonly { index: number; seq: number }[], repeat: boolean): void => {
    for (const node of list) {
      if ((steps += 1) > MAX_SNIPPET_STEPS) throw new TooLong();
      if (node.kind === "text") add(laidOut(node.text));
      else if (node.kind === "variable") {
        const value = lookup(node.name);
        if (value) add(value.replace(/\n/g, `\n${context.indentation ?? ""}`));
        else if (node.fallback) emit(node.fallback, open, repeat);
        else if (value === undefined) add(node.name);
      } else {
        const own = ++seq;
        const from = out.length;
        const defined = definitions.get(node.index);
        const children = node.children ?? defined?.children ?? null;
        const recursive = open.some((stop) => stop.index === node.index);
        if (children && !recursive) {
          // A repeat shows the default's text; the stops inside it belong to the original.
          emit(children, [...open, { index: node.index, seq: own }], repeat || !node.children);
        }
        if (repeat) continue;
        const list = ranges.get(node.index) ?? [];
        list.push({
          range: { from, to: out.length, seq: own, inside: open.map((stop) => stop.seq) },
          defines: !!node.children && defined?.children === node.children,
        });
        ranges.set(node.index, list);
      }
    }
  };
  try {
    emit(nodes, [], false);
  } catch (error) {
    if (error instanceof TooLong) return null;
    throw error;
  }

  const stops: SnippetStop[] = [...ranges.entries()]
    .sort(([a], [b]) => (a === 0 ? 1 : b === 0 ? -1 : a - b))
    .map(([index, list]) => {
      const primary = Math.max(0, list.findIndex((entry) => entry.defines));
      const ordered = [list[primary], ...list.filter((_, i) => i !== primary)];
      return { index, ranges: ordered.map((entry) => entry.range), choices: definitions.get(index)?.choices ?? null };
    });
  if (!ranges.has(0)) {
    stops.push({ index: 0, ranges: [{ from: out.length, to: out.length, seq: ++seq, inside: [] }], choices: null });
  }
  return { text: out, stops };
}

/** A snippet being filled in: where its stops are now, and which is active. */
export interface SnippetSession {
  stops: readonly SnippetStop[];
  active: number;
}

/** Null when there is nothing to walk: the caret just goes to `$0`. */
export function startSession(expanded: ExpandedSnippet, at: number): SnippetSession | null {
  if (expanded.stops.length < 2) return null;
  return {
    active: 0,
    stops: expanded.stops.map((stop) => ({
      ...stop,
      ranges: stop.ranges.map((range) => ({ ...range, from: range.from + at, to: range.to + at })),
    })),
  };
}

export function activeRange(session: SnippetSession): StopRange {
  return session.stops[session.active].ranges[0];
}

/**
 * Carries the stops through a change. Text typed in the active stop belongs to
 * it and to the stops around it; a stop the change wrote over is gone. Null
 * when the change cut across the active stop, which ends the session.
 */
export function moveSession(session: SnippetSession, change: TextChange): SnippetSession | null {
  const active = activeRange(session);
  const delta = change.insert.length - (change.to - change.from);
  const typedIn = change.from >= active.from && change.to <= active.to;
  if (!typedIn && change.from < active.to && change.to > active.from) return null;

  const move = (range: StopRange): StopRange | null => {
    if (typedIn && (range.seq === active.seq || active.inside.includes(range.seq))) {
      return { ...range, to: range.to + delta };
    }
    // An insertion on a shared edge: whatever was written later moves along.
    const behind = range.from > change.to || (range.from === change.to && (change.from < change.to || range.seq > active.seq || !typedIn));
    if (behind && range.from >= change.to) return { ...range, from: range.from + delta, to: range.to + delta };
    if (range.to <= change.from) return range;
    if (range.from <= change.from && range.to >= change.to) return { ...range, to: range.to + delta };
    return null;
  };

  const activeStop = session.stops[session.active];
  const stops: SnippetStop[] = [];
  for (const stop of session.stops) {
    const moved = stop.ranges.map(move).filter((range): range is StopRange => range !== null);
    if (moved.length > 0) stops.push({ ...stop, ranges: moved });
    else if (stop === activeStop) return null;
  }
  const index = stops.findIndex((stop) => stop.index === activeStop.index);
  return index === -1 || stops.length < 2 ? null : { stops, active: index };
}

/** A change to one repeat. Two empty repeats can share an offset, so it says which. */
export interface MirrorChange extends TextChange {
  seq: number;
  inside: readonly number[];
}

/** What makes the active stop's repeats read as it does, in document order. */
export function mirrorChanges(session: SnippetSession, text: string): MirrorChange[] {
  const [source, ...repeats] = session.stops[session.active].ranges;
  const value = text.slice(source.from, source.to);
  return repeats
    .filter((range) => text.slice(range.from, range.to) !== value && !source.inside.includes(range.seq) && !range.inside.includes(source.seq))
    .map((range) => ({ from: range.from, to: range.to, insert: value, seq: range.seq, inside: range.inside }))
    .sort((a, b) => a.from - b.from || a.seq - b.seq);
}

/** The session after `changes` from `mirrorChanges`: every stop where it now stands. */
export function applyMirrors(session: SnippetSession, changes: readonly MirrorChange[]): SnippetSession {
  const carry = (offset: number, seq: number, end: boolean) => {
    let delta = 0;
    for (const change of changes) {
      if (change.seq === seq || change.to > offset) continue;
      // On a shared edge an insertion moves what was written after it, and the end of a stop around it.
      const atEdge = change.to === offset && change.from === change.to;
      if (atEdge && change.seq > seq && !(end && change.inside.includes(seq))) continue;
      delta += change.insert.length - (change.to - change.from);
    }
    return offset + delta;
  };
  const move = (range: StopRange): StopRange => {
    const own = changes.find((change) => change.seq === range.seq);
    const from = carry(range.from, range.seq, false);
    if (own) return { ...range, from, to: from + own.insert.length };
    return { ...range, from, to: carry(range.to, range.seq, true) };
  };
  return { ...session, stops: session.stops.map((stop) => ({ ...stop, ranges: stop.ranges.map(move) })) };
}

/** The next or previous stop, or null past either end. */
export function stepSession(session: SnippetSession, delta: 1 | -1): SnippetSession | null {
  const next = session.active + delta;
  return next < 0 || next >= session.stops.length ? null : { ...session, active: next };
}

/** Whether the caret is still inside the snippet at all. */
export function sessionHolds(session: SnippetSession, start: number, end: number): boolean {
  let from = Infinity;
  let to = -Infinity;
  for (const stop of session.stops) {
    for (const range of stop.ranges) {
      from = Math.min(from, range.from);
      to = Math.max(to, range.to);
    }
  }
  return start >= from && end <= to;
}
