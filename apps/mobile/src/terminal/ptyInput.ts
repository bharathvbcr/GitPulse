/**
 * Pure TypeScript PTY key-mapping utilities (zero React Native imports so unit tests
 * can exercise control-code transformations directly in Node/Vitest).
 */

/**
 * Transforms a single character or CSI arrow key sequence into its Ctrl-modified byte
 * sequence when the accessory bar's `Ctrl` modifier is armed.
 *
 * Examples:
 * - `"c"` / `"C"` -> `"\x03"` (ETX / SIGINT)
 * - `"d"` / `"D"` -> `"\x04"` (EOT)
 * - `"l"` / `"L"` -> `"\x0c"` (FF / clear screen)
 * - `"z"` / `"Z"` -> `"\x1a"` (SUB / SIGTSTP)
 * - `"\x1b[A"` -> `"\x1b[1;5A"` (Ctrl+Up)
 */
export function applyCtrlModifier(input: string): string | null {
  if (!input) return null;

  // CSI arrow keys: ESC [ A/B/C/D -> ESC [ 1 ; 5 A/B/C/D
  if (input === "\x1b[A") return "\x1b[1;5A";
  if (input === "\x1b[B") return "\x1b[1;5B";
  if (input === "\x1b[C") return "\x1b[1;5C";
  if (input === "\x1b[D") return "\x1b[1;5D";

  if (input.length !== 1) {
    return null;
  }

  const code = input.charCodeAt(0);
  if (code === 0x20) {
    // Ctrl+Space -> NUL
    return "\x00";
  }
  if (code === 0x3f) {
    // Ctrl+? -> DEL
    return "\x7f";
  }
  // ASCII '@' (64) through '_' (95)
  if (code >= 0x40 && code <= 0x5f) {
    return String.fromCharCode(code & 0x1f);
  }
  // ASCII 'a' (97) through 'z' (122)
  if (code >= 0x61 && code <= 0x7a) {
    return String.fromCharCode(code & 0x1f);
  }
  return null;
}

export const PTY_ACCESSORY_KEYS: ReadonlyArray<{
  label: string;
  seq: string;
  tone?: "default" | "danger";
}> = [
  { label: "Esc", seq: "\x1b" },
  { label: "Tab", seq: "\t" },
  { label: "Ctrl-C", seq: "\x03", tone: "danger" },
  { label: "Enter", seq: "\r" },
  { label: "↑", seq: "\x1b[A" },
  { label: "↓", seq: "\x1b[B" },
  { label: "←", seq: "\x1b[D" },
  { label: "→", seq: "\x1b[C" },
];
