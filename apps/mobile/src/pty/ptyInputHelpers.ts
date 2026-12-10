export interface PtyAccessoryKey {
  readonly label: string;
  readonly seq: string;
  /** Optional single-character key code transformed when `Ctrl` is armed. */
  readonly ctrlChar?: string;
}

/**
 * Converts a single ASCII character into its control byte when `Ctrl` is armed:
 * - `a`..`z` / `A`..`Z` -> `0x01`..`0x1a`
 * - `@`, `[`, `\`, `]`, `^`, `_` -> `0x00`, `0x1b`..`0x1f`
 * Returns `null` if the input is not a single controllable ASCII character.
 */
export function applyCtrlModifier(input: string): string | null {
  if (input.length !== 1) return null;
  const code = input.charCodeAt(0);
  if ((code >= 0x61 && code <= 0x7a) || (code >= 0x41 && code <= 0x5a)) {
    return String.fromCharCode(code & 0x1f);
  }
  if (code >= 0x40 && code <= 0x5f) {
    return String.fromCharCode(code - 0x40);
  }
  return null;
}

/**
 * Resolves the wire sequence for an accessory bar key tap, honoring an armed `Ctrl` modifier.
 */
export function resolveAccessorySequence(key: PtyAccessoryKey, ctrlArmed: boolean): string {
  if (ctrlArmed) {
    const candidate = key.ctrlChar ?? (key.seq.length === 1 ? key.seq : "");
    const ctrlByte = candidate ? applyCtrlModifier(candidate) : null;
    if (ctrlByte !== null) {
      return ctrlByte;
    }
  }
  return key.seq;
}

export const PTY_ACCESSORY_KEYS: ReadonlyArray<PtyAccessoryKey> = [
  { label: "Esc", seq: "\x1b" },
  { label: "Tab", seq: "\t" },
  { label: "Enter", seq: "\r" },
  { label: "Ctrl-C", seq: "\x03", ctrlChar: "c" },
  { label: "↑", seq: "\x1b[A" },
  { label: "↓", seq: "\x1b[B" },
  { label: "←", seq: "\x1b[D" },
  { label: "→", seq: "\x1b[C" },
];
