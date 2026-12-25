// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Lines kept. The drawer shows recent output; the desktop has the rest. */
export const PTY_MAX_LINES = 1_000;
/** Longest line kept, so output with no newline stays bounded too. */
export const PTY_MAX_COLUMNS = 4_096;
/** Shown where output was lost, so a hole never reads as continuous text. */
export const PTY_GAP_MARKER = "[some output did not reach this phone]";

/** Longest escape sequence waited for; a longer one is malformed and dropped. */
const MAX_ESCAPE = 4_096;

function base64ToBytes(b64: string): Uint8Array {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

/**
 * Plain text of a terminal stream, bounded in memory.
 *
 * This is a readable log, not a terminal emulator: it applies what changes the
 * text of the current line (CR, backspace, erase) and screen clears, and drops
 * colours, titles, clipboard writes and cursor addressing. Characters and
 * escape sequences split between two chunks are joined.
 */
export class PtyTextBuffer {
  private lines: string[] = [""];
  private column = 0;
  private held = "";
  private decoder = new TextDecoder("utf-8");

  push(dataB64: string): void {
    let bytes: Uint8Array;
    try {
      bytes = base64ToBytes(dataB64);
    } catch {
      this.markGap();
      return;
    }
    this.write(this.decoder.decode(bytes, { stream: true }));
  }

  /** Records that output is missing here, and forgets half-read state from before it. */
  markGap(): void {
    this.held = "";
    this.decoder = new TextDecoder("utf-8");
    if (this.lines[this.lines.length - 1] !== "") this.newline();
    this.lines[this.lines.length - 1] = PTY_GAP_MARKER;
    this.newline();
  }

  text(): string {
    return this.lines.join("\n");
  }

  private write(chunk: string): void {
    const input = this.held + chunk;
    this.held = "";
    let i = 0;
    while (i < input.length) {
      const code = input.charCodeAt(i);
      if (code === 0x1b) {
        const end = this.escape(input, i);
        if (end < 0) {
          if (input.length - i <= MAX_ESCAPE) this.held = input.slice(i);
          return;
        }
        i = end;
      } else if (code < 0x20 || code === 0x7f) {
        if (code === 0x0a) this.newline();
        else if (code === 0x0d) this.column = 0;
        else if (code === 0x08) this.column = Math.max(0, this.column - 1);
        else if (code === 0x09) this.put(" ".repeat(8 - (this.column % 8)));
        i += 1;
      } else {
        let j = i + 1;
        while (j < input.length) {
          const c = input.charCodeAt(j);
          if (c < 0x20 || c === 0x7f) break;
          j += 1;
        }
        this.put(input.slice(i, j));
        i = j;
      }
    }
  }

  /** Handles the sequence at `start`; returns the index after it, or -1 if it is incomplete. */
  private escape(input: string, start: number): number {
    const kind = input[start + 1];
    if (kind === undefined) return -1;
    if (kind === "[") {
      let i = start + 2;
      while (i < input.length) {
        const c = input.charCodeAt(i);
        if (c >= 0x40 && c <= 0x7e) {
          this.csi(input[i]!, input.slice(start + 2, i));
          return i + 1;
        }
        // Not part of a CSI sequence: it was cut short, so read on from here.
        if (c < 0x20 || c > 0x7e) return i;
        i += 1;
      }
      return -1;
    }
    // OSC, DCS, SOS, PM and APC carry text up to BEL or ST. None of it is output.
    if ("]PX^_".includes(kind)) {
      for (let i = start + 2; i < input.length; i += 1) {
        if (input.charCodeAt(i) === 0x07) return i + 1;
        if (input.charCodeAt(i) === 0x1b) {
          if (i + 1 >= input.length) return -1;
          return input[i + 1] === "\\" ? i + 2 : i;
        }
      }
      return -1;
    }
    // ESC ( B and friends take one more character.
    if (" #%()*+-./".includes(kind)) return start + 2 < input.length ? start + 3 : -1;
    if (kind === "c") this.clear();
    return start + 2;
  }

  private csi(final: string, params: string): void {
    const last = this.lines.length - 1;
    if (final === "J" && (params === "2" || params === "3")) {
      this.clear();
    } else if (final === "K") {
      if (params === "" || params === "0") {
        this.lines[last] = this.lines[last]!.slice(0, this.column);
      } else if (params === "2") {
        this.lines[last] = "";
      }
    } else if (final === "h" && params === "?1049") {
      // A full-screen program starts on an empty screen.
      this.clear();
    }
  }

  private put(text: string): void {
    const last = this.lines.length - 1;
    const line = this.lines[last]!;
    const before = line.slice(0, this.column).padEnd(this.column);
    const next = before + text + line.slice(this.column + text.length);
    this.lines[last] = next.slice(0, PTY_MAX_COLUMNS);
    this.column = Math.min(this.column + text.length, PTY_MAX_COLUMNS);
  }

  private newline(): void {
    this.lines.push("");
    this.column = 0;
    // Trimmed in batches, so a flood of lines costs one move per batch.
    if (this.lines.length > PTY_MAX_LINES * 2) {
      this.lines = this.lines.slice(-PTY_MAX_LINES);
    }
  }

  private clear(): void {
    this.lines = [""];
    this.column = 0;
  }
}
