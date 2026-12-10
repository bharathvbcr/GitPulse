import { colors } from "../theme/tokens";

/** Maximum number of rendered lines retained in the PTY ring buffer. */
export const MAX_PTY_LINES = 2000;

/** Maximum byte/character length retained per line to prevent UI thread stalls. */
export const MAX_PTY_LINE_BYTES = 4096;

/** Maximum buffered bytes for an incomplete escape sequence across chunks. */
const MAX_PENDING_ESCAPE_CHARS = 256;

export interface AnsiStyle {
  readonly fg?: string;
  readonly bg?: string;
  readonly bold?: boolean;
  readonly dim?: boolean;
  readonly italic?: boolean;
  readonly underline?: boolean;
  readonly inverse?: boolean;
}

export interface AnsiSpan {
  readonly text: string;
  readonly style: AnsiStyle;
}

export interface AnsiLine {
  readonly id: number;
  readonly spans: readonly AnsiSpan[];
  readonly plainText: string;
  readonly truncated?: boolean;
}

/** Theme-aligned standard 8-color ANSI palette (SGR 30–37 / 40–47). */
const ANSI_STANDARD_COLORS: readonly string[] = [
  "#0F172A", // 0 black
  colors.danger, // 1 red
  colors.success, // 2 green
  colors.warning, // 3 yellow
  colors.info, // 4 blue
  "#C084FC", // 5 magenta
  colors.accent, // 6 cyan
  colors.text, // 7 white
];

/** Theme-aligned bright 8-color ANSI palette (SGR 90–97 / 100–107). */
const ANSI_BRIGHT_COLORS: readonly string[] = [
  colors.textDim, // 8 bright black / gray
  "#F87171", // 9 bright red
  "#4ADE80", // 10 bright green
  "#FBBF24", // 11 bright yellow
  "#93C5FD", // 12 bright blue
  "#E879F9", // 13 bright magenta
  "#67E8F9", // 14 bright cyan
  "#FFFFFF", // 15 bright white
];

function ansi256ToHex(index: number): string {
  const n = index & 0xff;
  if (n < 8) return ANSI_STANDARD_COLORS[n]!;
  if (n < 16) return ANSI_BRIGHT_COLORS[n - 8]!;
  if (n < 232) {
    const cube = n - 16;
    const r = Math.floor(cube / 36);
    const g = Math.floor((cube % 36) / 6);
    const b = cube % 6;
    const scale = (v: number) => (v === 0 ? 0 : 55 + v * 40);
    return rgbToHex(scale(r), scale(g), scale(b));
  }
  const gray = 8 + (n - 232) * 10;
  return rgbToHex(gray, gray, gray);
}

function rgbToHex(r: number, g: number, b: number): string {
  const clamp = (v: number) => Math.max(0, Math.min(255, v | 0)).toString(16).padStart(2, "0");
  return `#${clamp(r)}${clamp(g)}${clamp(b)}`;
}

function stylesEqual(a: AnsiStyle, b: AnsiStyle): boolean {
  return (
    a.fg === b.fg &&
    a.bg === b.bg &&
    a.bold === b.bold &&
    a.dim === b.dim &&
    a.italic === b.italic &&
    a.underline === b.underline &&
    a.inverse === b.inverse
  );
}

/**
 * Decodes standard base64 into raw bytes (`Uint8Array`) without Latin-1 corruption.
 */
export function decodeBase64ToUint8Array(inputB64: string): Uint8Array {
  const trimmed = inputB64.trim();
  if (trimmed.length === 0) {
    return new Uint8Array(0);
  }
  const g = globalThis as unknown as {
    Buffer?: { from(s: string, enc: string): Uint8Array };
    atob?: (s: string) => string;
  };
  if (g.Buffer) {
    const buf = g.Buffer.from(trimmed, "base64");
    return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
  }
  if (g.atob) {
    const binary = g.atob(trimmed);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return bytes;
  }
  throw new Error("Base64 decoder unavailable in current runtime.");
}

/**
 * Applies an SGR parameter list (e.g. `1;32`, `38;5;208`, `38;2;255;0;128`, `0`)
 * to the current style state, returning the updated immutable `AnsiStyle`.
 */
export function applySgrParams(current: AnsiStyle, rawParams: string): AnsiStyle {
  const parts = rawParams.length === 0 ? [0] : rawParams.split(";").map((p) => (p === "" ? 0 : Number.parseInt(p, 10)));
  let next: {
    fg?: string;
    bg?: string;
    bold?: boolean;
    dim?: boolean;
    italic?: boolean;
    underline?: boolean;
    inverse?: boolean;
  } = { ...current };

  for (let i = 0; i < parts.length; i += 1) {
    const code = parts[i];
    if (Number.isNaN(code)) continue;
    if (code === 0) {
      next = {};
    } else if (code === 1) {
      next.bold = true;
    } else if (code === 2) {
      next.dim = true;
    } else if (code === 3) {
      next.italic = true;
    } else if (code === 4) {
      next.underline = true;
    } else if (code === 7) {
      next.inverse = true;
    } else if (code === 22) {
      delete next.bold;
      delete next.dim;
    } else if (code === 23) {
      delete next.italic;
    } else if (code === 24) {
      delete next.underline;
    } else if (code === 27) {
      delete next.inverse;
    } else if (code >= 30 && code <= 37) {
      next.fg = ANSI_STANDARD_COLORS[code - 30];
    } else if (code === 38) {
      const mode = parts[i + 1];
      if (mode === 5 && i + 2 < parts.length && !Number.isNaN(parts[i + 2])) {
        next.fg = ansi256ToHex(parts[i + 2]!);
        i += 2;
      } else if (
        mode === 2 &&
        i + 4 < parts.length &&
        !Number.isNaN(parts[i + 2]) &&
        !Number.isNaN(parts[i + 3]) &&
        !Number.isNaN(parts[i + 4])
      ) {
        next.fg = rgbToHex(parts[i + 2]!, parts[i + 3]!, parts[i + 4]!);
        i += 4;
      }
    } else if (code === 39) {
      delete next.fg;
    } else if (code >= 40 && code <= 47) {
      next.bg = ANSI_STANDARD_COLORS[code - 40];
    } else if (code === 48) {
      const mode = parts[i + 1];
      if (mode === 5 && i + 2 < parts.length && !Number.isNaN(parts[i + 2])) {
        next.bg = ansi256ToHex(parts[i + 2]!);
        i += 2;
      } else if (
        mode === 2 &&
        i + 4 < parts.length &&
        !Number.isNaN(parts[i + 2]) &&
        !Number.isNaN(parts[i + 3]) &&
        !Number.isNaN(parts[i + 4])
      ) {
        next.bg = rgbToHex(parts[i + 2]!, parts[i + 3]!, parts[i + 4]!);
        i += 4;
      }
    } else if (code === 49) {
      delete next.bg;
    } else if (code >= 90 && code <= 97) {
      next.fg = ANSI_BRIGHT_COLORS[code - 90];
    } else if (code >= 100 && code <= 107) {
      next.bg = ANSI_BRIGHT_COLORS[code - 100];
    }
  }

  return next;
}

interface MutableLine {
  id: number;
  spans: AnsiSpan[];
  plainText: string;
  truncated: boolean;
}

/**
 * Streaming UTF-8 + ANSI SGR/CSI parser backed by a bounded ring buffer.
 *
 * - Decodes base64 chunks via `TextDecoder("utf-8", { stream: true })` so multi-byte
 *   UTF-8 codepoints split across chunks render cleanly.
 * - Converts SGR sequences (`\x1b[...m`) into theme-aligned spans and strips unsupported
 *   CSI/OSC/ESC cursor-control sequences cleanly, including across chunk boundaries.
 * - Caps retained scrollback at `maxLines` (default 2,000) and per-line length at
 *   `maxLineBytes` (default 4,096) to prevent UI thread stalls on noisy streams.
 */
export class PtyAnsiRingBuffer {
  private readonly maxLines: number;
  private readonly maxLineBytes: number;
  private decoder: InstanceType<typeof TextDecoder>;
  private style: AnsiStyle = {};
  private pendingEscape = "";
  private pendingCarriageReturn = false;
  private nextLineId = 1;
  private lines: MutableLine[] = [];
  private activeLine: MutableLine;
  private hasActiveContent = false;

  constructor(options?: { maxLines?: number; maxLineBytes?: number }) {
    this.maxLines = Math.max(1, options?.maxLines ?? MAX_PTY_LINES);
    this.maxLineBytes = Math.max(64, options?.maxLineBytes ?? MAX_PTY_LINE_BYTES);
    this.decoder = new TextDecoder("utf-8", { fatal: false });
    this.activeLine = this.createLine();
  }

  /** Clears all buffered lines, style state, and streaming UTF-8 decoder state. */
  reset(): void {
    this.decoder = new TextDecoder("utf-8", { fatal: false });
    this.style = {};
    this.pendingEscape = "";
    this.pendingCarriageReturn = false;
    this.lines = [];
    this.activeLine = this.createLine();
    this.hasActiveContent = false;
  }

  /** Appends a base64-encoded UTF-8/ANSI chunk (e.g. `pty_output.data_b64` or transcript). */
  appendBase64(dataB64: string): readonly AnsiLine[] {
    if (!dataB64) return this.getLines();
    const bytes = decodeBase64ToUint8Array(dataB64);
    return this.appendBytes(bytes);
  }

  /** Appends raw UTF-8/ANSI bytes using streaming `TextDecoder("utf-8", { stream: true })`. */
  appendBytes(bytes: Uint8Array): readonly AnsiLine[] {
    if (bytes.length === 0) return this.getLines();
    const text = this.decoder.decode(bytes, { stream: true });
    if (text.length > 0) {
      this.appendDecodedText(text);
    }
    return this.getLines();
  }

  /** Returns an immutable snapshot array of rendered lines (<= `maxLines`) for `FlashList`. */
  getLines(): readonly AnsiLine[] {
    const out: AnsiLine[] = this.lines.map((line) => ({
      id: line.id,
      spans: line.spans,
      plainText: line.plainText,
      truncated: line.truncated || undefined,
    }));
    if (this.hasActiveContent || out.length === 0) {
      out.push({
        id: this.activeLine.id,
        spans: this.activeLine.spans,
        plainText: this.activeLine.plainText,
        truncated: this.activeLine.truncated || undefined,
      });
    }
    if (out.length > this.maxLines) {
      return out.slice(out.length - this.maxLines);
    }
    return out;
  }

  private createLine(): MutableLine {
    const id = this.nextLineId;
    this.nextLineId += 1;
    return {
      id,
      spans: [],
      plainText: "",
      truncated: false,
    };
  }

  private commitActiveLine(): void {
    this.lines.push(this.activeLine);
    if (this.lines.length > this.maxLines) {
      this.lines.splice(0, this.lines.length - this.maxLines);
    }
    this.activeLine = this.createLine();
    this.hasActiveContent = false;
  }

  private clearActiveLine(): void {
    this.activeLine = {
      id: this.activeLine.id,
      spans: [],
      plainText: "",
      truncated: false,
    };
  }

  private appendTextSegment(segment: string): void {
    if (segment.length === 0) return;
    this.hasActiveContent = true;

    const remaining = this.maxLineBytes - this.activeLine.plainText.length;
    if (remaining <= 0) {
      this.activeLine.truncated = true;
      return;
    }

    let text = segment;
    if (text.length > remaining) {
      text = text.slice(0, remaining);
      this.activeLine.truncated = true;
    }

    this.activeLine.plainText += text;
    const prev = this.activeLine.spans[this.activeLine.spans.length - 1];
    if (prev && stylesEqual(prev.style, this.style)) {
      this.activeLine.spans[this.activeLine.spans.length - 1] = {
        text: prev.text + text,
        style: prev.style,
      };
    } else {
      this.activeLine.spans.push({
        text,
        style: this.style,
      });
    }
  }

  private appendDecodedText(chunk: string): void {
    const input = this.pendingEscape.length > 0 ? this.pendingEscape + chunk : chunk;
    this.pendingEscape = "";

    let i = 0;
    let textStart = 0;

    const flushPlain = (end: number) => {
      if (end > textStart) {
        if (this.pendingCarriageReturn) {
          this.clearActiveLine();
          this.pendingCarriageReturn = false;
        }
        this.appendTextSegment(input.slice(textStart, end));
      }
    };

    while (i < input.length) {
      const ch = input.charCodeAt(i);

      if (ch === 0x1b) {
        // ESC sequence
        flushPlain(i);
        const consumed = this.consumeEscapeSequence(input, i);
        if (consumed === -1) {
          // Incomplete escape sequence at chunk end — buffer for next chunk.
          const tail = input.slice(i);
          this.pendingEscape = tail.length <= MAX_PENDING_ESCAPE_CHARS ? tail : "";
          return;
        }
        i += consumed;
        textStart = i;
        continue;
      }

      if (ch === 0x0d) {
        // '\r'
        flushPlain(i);
        this.pendingCarriageReturn = true;
        i += 1;
        textStart = i;
        continue;
      }

      if (ch === 0x0a) {
        // '\n'
        flushPlain(i);
        this.pendingCarriageReturn = false;
        this.commitActiveLine();
        i += 1;
        textStart = i;
        continue;
      }

      if (ch === 0x08) {
        // Backspace: drop last char on active line if present
        flushPlain(i);
        this.applyBackspace();
        i += 1;
        textStart = i;
        continue;
      }

      if (ch < 0x20 && ch !== 0x09) {
        // Strip non-printable C0 control chars (e.g. BEL 0x07) other than TAB
        flushPlain(i);
        i += 1;
        textStart = i;
        continue;
      }

      i += 1;
    }

    flushPlain(input.length);
  }

  private applyBackspace(): void {
    if (this.activeLine.plainText.length === 0) return;
    this.activeLine.plainText = this.activeLine.plainText.slice(0, -1);
    const last = this.activeLine.spans[this.activeLine.spans.length - 1];
    if (!last) return;
    if (last.text.length <= 1) {
      this.activeLine.spans.pop();
    } else {
      this.activeLine.spans[this.activeLine.spans.length - 1] = {
        text: last.text.slice(0, -1),
        style: last.style,
      };
    }
  }

  /**
   * Consumes an ESC sequence starting at `start` in `input`.
   * Returns number of characters consumed, or `-1` if incomplete at end of `input`.
   */
  private consumeEscapeSequence(input: string, start: number): number {
    if (start + 1 >= input.length) return -1;
    const next = input.charCodeAt(start + 1);

    // CSI: ESC [ ... final-byte (0x40..0x7E)
    if (next === 0x5b) {
      let j = start + 2;
      while (j < input.length) {
        const code = input.charCodeAt(j);
        if (code >= 0x40 && code <= 0x7e) {
          const finalChar = input[j];
          const params = input.slice(start + 2, j);
          if (finalChar === "m") {
            this.style = applySgrParams(this.style, params);
          }
          // All other CSI sequences (cursor movement, erase, private modes) are stripped cleanly.
          return j - start + 1;
        }
        j += 1;
      }
      return -1;
    }

    // OSC: ESC ] ... (BEL 0x07 or ST ESC \)
    if (next === 0x5d) {
      let j = start + 2;
      while (j < input.length) {
        const code = input.charCodeAt(j);
        if (code === 0x07) {
          return j - start + 1;
        }
        if (code === 0x1b) {
          if (j + 1 >= input.length) return -1;
          if (input.charCodeAt(j + 1) === 0x5c) {
            return j - start + 2;
          }
        }
        j += 1;
      }
      return -1;
    }

    // Charset selection ESC ( X / ESC ) X
    if (next === 0x28 || next === 0x29) {
      if (start + 2 >= input.length) return -1;
      return 3;
    }

    // Standard 2-byte ESC sequence (e.g. ESC 7, ESC 8, ESC c)
    return 2;
  }
}
