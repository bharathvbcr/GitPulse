/**
 * Pure terminal copy utilities: trailing-whitespace normalization,
 * drag-coalesced select-to-copy controller, write-only OSC 52 parsing, and
 * Markdown/agent-ready formatting.
 */

export const MAX_OSC52_BASE64_BYTES = 1_400_000;
export const MAX_AGENT_SELECTION_BYTES = 16 * 1024;

/**
 * Strips trailing spaces/tabs before line breaks and at the end of a terminal
 * selection while preserving leading indentation and interior spacing.
 */
export function normalizeSelectedText(raw: string): string {
  if (!raw) return "";
  return raw.replace(/[ \t]+(\r?\n)/g, "$1").replace(/[ \t]+$/, "");
}

export interface SelectToCopyDeps {
  enabled: () => boolean;
  hasSelection: () => boolean;
  getSelection: () => string;
  copy: (text: string) => Promise<boolean>;
  onCopied?: (text: string) => void;
}

export interface SelectToCopyController {
  onPointerDown(button: number): void;
  onPointerUp(): void;
  onSelectionChange(): void;
  reset(): void;
}

/**
 * Coalesces selection changes during a left-button drag so the clipboard is
 * written once on pointer release rather than on every dragged cell.
 * Outside a pointer drag (double/triple-click or programmatic select), copies
 * immediately when a non-whitespace selection is present.
 */
export function createSelectToCopyController(
  deps: SelectToCopyDeps,
): SelectToCopyController {
  let pointerSelecting = false;
  let pending = false;
  let lastCopied: string | null = null;

  function flush() {
    pending = false;
    if (!deps.enabled()) return;
    if (!deps.hasSelection()) {
      lastCopied = null;
      return;
    }
    const normalized = normalizeSelectedText(deps.getSelection());
    if (normalized.trim().length === 0) return;
    if (normalized === lastCopied) return;
    lastCopied = normalized;
    void Promise.resolve(deps.copy(normalized))
      .then((ok) => {
        if (ok) {
          deps.onCopied?.(normalized);
        } else if (lastCopied === normalized) {
          lastCopied = null;
        }
      })
      .catch(() => {
        if (lastCopied === normalized) lastCopied = null;
      });
  }

  return {
    onPointerDown(button: number) {
      if (button === 0) {
        pointerSelecting = true;
      }
    },
    onPointerUp() {
      if (!pointerSelecting) return;
      pointerSelecting = false;
      if (pending) flush();
    },
    onSelectionChange() {
      if (!deps.hasSelection()) {
        lastCopied = null;
        pending = false;
        return;
      }
      if (!deps.enabled()) return;
      if (pointerSelecting) {
        pending = true;
        return;
      }
      flush();
    },
    reset() {
      pointerSelecting = false;
      pending = false;
      lastCopied = null;
    },
  };
}

/**
 * Foreground processes that are Waylode's own agent launchers on this Mac.
 * An OSC 52 write from one of these is the product copying on the user's
 * behalf; from anything else (a shell that has `ssh`ed somewhere, `cat` of a
 * hostile file) it is untrusted PTY output.
 */
const LOCAL_OSC52_LAUNCHERS: ReadonlySet<string> = new Set([
  // Every name the backend's agent classifier reports as `TerminalContext.agent`
  // (`AgentKind::name`, pinned by scripts/local-launcher-contract.test.ts) ...
  "claude",
  "codex",
  "antigravity",
  "devcouncil",
  "manvi",
  "cursor",
  "grok",
  // ... and the CLI's own process name, seen when a host predates that field.
  // Nothing the backend cannot classify belongs here: a launcher it does not
  // know is labelled not local in its notices, and must be treated the same
  // here (pinned both ways by the contract test).
  "agy",
]);

/**
 * Whether `foreground` names one of Waylode's own agent launchers on this Mac.
 * The one classifier for "is this tab's foreground a local launcher" (OSC 52
 * consent here; the OSC 7501 notice label in spec 004 [T-41]).
 *
 * Pass the backend's classified `agent` when the terminal context has one,
 * else the process name: Claude Code runs as a version-named binary, so its
 * process name is a version number. A path is reduced to its last component.
 * An unknown or missing foreground is not a launcher.
 */
export function isLocalLauncher(foreground: string | null | undefined): boolean {
  const name = (foreground ?? "").trim().split(/[\\/]/).pop()?.toLowerCase() ?? "";
  return LOCAL_OSC52_LAUNCHERS.has(name);
}

export type Osc52Answer = "allow" | "deny";

/** One tab's remembered answer to the OSC 52 question; `null` until answered. */
export interface Osc52TabState {
  readonly answer: Osc52Answer | null;
}

export type Osc52Decision = "allow" | "ask" | "deny";

export function newOsc52TabState(): Osc52TabState {
  return { answer: null };
}

/** A tab's state once the user has answered. */
export function recordOsc52Answer(answer: Osc52Answer): Osc52TabState {
  return { answer };
}

/**
 * Structured foreground descriptor for an OSC 52 write, separating local
 * launcher trust from the program name shown in prompts or feedback.
 */
export interface Osc52Foreground {
  readonly program: string | null;
  readonly localLauncher: boolean;
}

function resolveOsc52Foreground(
  foreground: Osc52Foreground | string | null | undefined,
): Osc52Foreground {
  if (foreground !== null && foreground !== undefined && typeof foreground === "object") {
    return { program: foreground.program ?? null, localLauncher: foreground.localLauncher };
  }
  const program = foreground ?? null;
  return { program, localLauncher: isLocalLauncher(program) };
}

/**
 * Decides whether an OSC 52 clipboard write from a tab may reach the system
 * clipboard. Pure: the caller owns the per-tab state and stores the returned one.
 *
 * - A known local launcher is allowed and leaves the state untouched.
 * - Otherwise the first write asks, and keeps asking until the user answers.
 * - After an answer, that tab follows it. Nothing is shared between tabs.
 *
 * `foreground` may be a structured `Osc52Foreground` (separating launcher trust
 * from display name) or a legacy foreground process name/path; an explicit
 * `localLauncher` flag overrides both. An unknown or missing foreground is
 * treated as not a launcher.
 */
export function osc52WriteDecision(
  state: Osc52TabState,
  foreground: Osc52Foreground | string | null | undefined,
  localLauncher?: boolean,
): { decision: Osc52Decision; state: Osc52TabState } {
  const resolved = resolveOsc52Foreground(foreground);
  if (localLauncher ?? resolved.localLauncher) return { decision: "allow", state };
  return { decision: state.answer ?? "ask", state };
}

/** What a tab's OSC 52 gate needs from the terminal around it. */
export interface Osc52GateDeps {
  /**
   * The foreground program when the write arrived: either a structured
   * `Osc52Foreground` (separating launcher trust from display program name) or
   * a legacy `string | null` where launcher trust is inferred via
   * `isLocalLauncher`. Bounded by the caller. A rejection or `null` is an
   * unknown foreground, which asks; it never allows.
   */
  readForeground: () => Promise<Osc52Foreground | string | null>;
  /** Puts text on the system clipboard (and shows the copied flash). */
  copy: (text: string, program?: string | null) => void;
  /** The question opened (`true`, with the foreground program name if known) or was answered (`false`). */
  onAskChange: (asking: boolean, program?: string | null) => void;
  /** False once the tab is gone; a write that resolves after that is dropped. */
  isLive: () => boolean;
}

export interface Osc52Gate {
  /** A decoded OSC 52 write from the tab's output. */
  write(text: string): Promise<void>;
  /** The person's answer to the open question, from a click on the prompt. */
  answer(answer: Osc52Answer): void;
  /** Whether a question is open. */
  readonly asking: boolean;
  /**
   * Drops a held write and closes the question without answering it: the
   * process that wrote it is gone (the tab restarted). The tab's answer, if
   * one was given, stands.
   */
  discardHeld(): void;
}

/**
 * One tab's OSC 52 consent: every clipboard write from the tab's output goes
 * through [`osc52WriteDecision`] with the foreground read at that moment.
 *
 * - A local launcher's write is copied; a denied tab's is dropped.
 * - Otherwise the write is held and the question opens. While it is open only
 *   the latest held write is kept, so a burst never queues clipboard writes.
 * - At most one foreground read is in flight; writes that arrive meanwhile
 *   replace the waiting one.
 * - The answer is remembered for this tab (a restart in the same tab keeps it)
 *   and an "allow" copies the held write.
 *
 * Known limit: the foreground is read when the write is handled, not when the
 * program wrote it, so a launcher that takes the foreground in between is
 * read as the writer.
 */
export function createOsc52Gate(deps: Osc52GateDeps): Osc52Gate {
  let state = newOsc52TabState();
  let held: string | null = null;
  let heldProgram: string | null = null;
  /** The newest write waiting for the foreground read in flight. */
  let latest: string | null = null;
  let reading = false;
  return {
    get asking() {
      return held !== null;
    },
    async write(text: string): Promise<void> {
      // One foreground read at a time: a burst (`cat` of a file full of OSC 52)
      // replaces the waiting write instead of starting a read per sequence,
      // and the newest write is the one decided.
      latest = text;
      if (reading) return;
      reading = true;
      let rawForeground: Osc52Foreground | string | null = null;
      try {
        rawForeground = await deps.readForeground();
      } catch {
        rawForeground = null;
      } finally {
        reading = false;
      }
      const newest = latest;
      latest = null;
      if (newest === null || !deps.isLive()) return;
      const { program, localLauncher } = resolveOsc52Foreground(rawForeground);
      const out = osc52WriteDecision(state, program, localLauncher);
      state = out.state;
      if (out.decision === "allow") {
        deps.copy(newest, program);
        return;
      }
      if (out.decision === "deny") return;
      const opening = held === null;
      const programChanged = !opening && heldProgram !== program;
      held = newest;
      heldProgram = program;
      if (opening || programChanged) deps.onAskChange(true, program);
    },
    discardHeld(): void {
      latest = null;
      if (held === null) return;
      held = null;
      heldProgram = null;
      deps.onAskChange(false, null);
    },
    answer(answer: Osc52Answer): void {
      if (held === null) return;
      state = recordOsc52Answer(answer);
      const text = held;
      const program = heldProgram;
      held = null;
      heldProgram = null;
      deps.onAskChange(false, null);
      if (answer === "allow" && deps.isLive()) deps.copy(text, program);
    },
  };
}

/**
 * Parses a write-only OSC 52 clipboard payload (`<targets>;<base64>`).
 *
 * Security invariants:
 * - Clipboard read queries (`?`) always return `null` and are never answered.
 * - Base64 payloads are capped at `MAX_OSC52_BASE64_BYTES` (~1 MiB UTF-8).
 * - Invalid UTF-8 and embedded NUL bytes are rejected.
 */
export function parseOsc52(payload: string): string | null {
  if (!payload || payload.length > MAX_OSC52_BASE64_BYTES + 32) return null;
  const sep = payload.indexOf(";");
  if (sep < 0) return null;

  const targets = payload.slice(0, sep).trim();
  if (targets && !/^[cps0-7]+$/.test(targets)) return null;

  const rawB64 = payload.slice(sep + 1).replace(/[\r\n\t ]+/g, "");
  if (!rawB64 || rawB64 === "?" || rawB64.length > MAX_OSC52_BASE64_BYTES) {
    return null;
  }
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(rawB64)) return null;
  if (rawB64.includes("=") && !/=+$/.test(rawB64)) return null;

  const unpaddedLen = rawB64.replace(/=+$/, "").length;
  if (unpaddedLen % 4 === 1) return null;
  const padded =
    rawB64.length % 4 === 0
      ? rawB64
      : rawB64 + "=".repeat(4 - (rawB64.length % 4));

  try {
    const binary = atob(padded);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) {
      bytes[i] = binary.charCodeAt(i);
    }
    const decoded = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    if (!decoded || decoded.includes("\0")) return null;
    return decoded;
  } catch {
    return null;
  }
}

function chooseFence(body: string): string {
  let longest = 2;
  for (const match of body.matchAll(/`{3,}/g)) {
    if (match[0].length > longest) longest = match[0].length;
  }
  return "`".repeat(longest + 1);
}

/**
 * Formats terminal output (with optional command, cwd, and exit code metadata)
 * as a fenced Markdown block ready to paste into issues, PRs, or chat.
 */
export function formatTerminalMarkdownBlock(opts: {
  text: string;
  command?: string | null;
  cwd?: string | null;
  exitCode?: number | null;
}): string {
  const lines: string[] = [];
  if (opts.cwd && opts.cwd.trim()) {
    lines.push(`# cwd: ${opts.cwd.trim()}`);
  }
  if (opts.command && opts.command.trim()) {
    lines.push(`$ ${opts.command.trim()}`);
  }
  if (opts.exitCode !== null && opts.exitCode !== undefined) {
    lines.push(`# exit ${opts.exitCode}`);
  }
  const cleanText = normalizeSelectedText(opts.text).replace(/\n+$/, "");
  if (cleanText) {
    lines.push(cleanText);
  }
  const body = lines.join("\n");
  const fence = chooseFence(body);
  return `${fence}text\n${body}\n${fence}`;
}

/**
 * Formats selected terminal text for handing to a coding agent session,
 * bounded to `MAX_AGENT_SELECTION_BYTES`.
 */
export function formatSelectionForAgent(opts: {
  text: string;
  cwd?: string | null;
}): string {
  const cleanText = normalizeSelectedText(opts.text).replace(/\n+$/, "");
  const bounded =
    cleanText.length > MAX_AGENT_SELECTION_BYTES
      ? `${cleanText.slice(0, MAX_AGENT_SELECTION_BYTES)}\n… [truncated]`
      : cleanText;
  const cwdPart =
    opts.cwd && opts.cwd.trim() ? ` (in \`${opts.cwd.trim()}\`)` : "";
  const fence = chooseFence(bounded);
  return `Terminal output${cwdPart}:\n${fence}text\n${bounded}\n${fence}`;
}
