/**
 * Pure keyboard modifier and composer state transitions for `PtyAccessoryBar`.
 *
 * Extracted so unit tests can verify Ctrl (`0x01`–`0x1A`), Enter (`\r`), UTF-8
 * composer dispatch, and locked-mode suppression deterministically in Node/Vitest.
 */

/**
 * Converts an ASCII letter (`a`–`z` or `A`–`Z`) into its corresponding terminal
 * control byte (`0x01` through `0x1A`). Returns `null` for non-letter inputs.
 */
export function toControlByte(char: string): string | null {
  if (char.length === 0) return null;
  const code = char.toUpperCase().charCodeAt(0);
  if (code >= 65 && code <= 90) {
    return String.fromCharCode(code - 64);
  }
  return null;
}

export interface AccessoryDispatchResult {
  /** Sequence to send over `pty_input`, or `null` if nothing should be dispatched. */
  readonly sequence: string | null;
  /** Updated `ctrlArmed` toggle state after this interaction. */
  readonly nextCtrlArmed: boolean;
  /** Updated composer text draft after this interaction. */
  readonly nextDraft: string;
}

/**
 * Handles a change in the native `TextInput` composer.
 *
 * - When `enabled` is `false`, strictly suppresses dispatch and resets state.
 * - When `ctrlArmed` is `true` and the user enters a letter (e.g. `d`), emits its
 *   control byte (`0x04`), resets `ctrlArmed` to `false`, and leaves the draft empty.
 * - Otherwise stores the typed UTF-8 text in the composer draft until Send/Submit.
 */
export function handleComposerChange(params: {
  enabled: boolean;
  previousDraft: string;
  nextText: string;
  ctrlArmed: boolean;
}): AccessoryDispatchResult {
  if (!params.enabled) {
    return { sequence: null, nextCtrlArmed: false, nextDraft: "" };
  }
  if (params.ctrlArmed && params.nextText.length > params.previousDraft.length) {
    const inserted = params.nextText.slice(params.previousDraft.length);
    const firstChar = inserted.charAt(0);
    const ctrlByte = toControlByte(firstChar);
    if (ctrlByte !== null) {
      return {
        sequence: ctrlByte,
        nextCtrlArmed: false,
        nextDraft: params.previousDraft,
      };
    }
    return {
      sequence: null,
      nextCtrlArmed: false,
      nextDraft: params.nextText,
    };
  }
  return {
    sequence: null,
    nextCtrlArmed: params.ctrlArmed,
    nextDraft: params.nextText,
  };
}

/**
 * Handles pressing the Send button or keyboard Return on the composer.
 * Sends the draft UTF-8 text followed by `\r` when non-empty (or does nothing when empty/locked).
 */
export function handleComposerSubmit(params: {
  enabled: boolean;
  draft: string;
  ctrlArmed: boolean;
}): AccessoryDispatchResult {
  if (!params.enabled) {
    return { sequence: null, nextCtrlArmed: false, nextDraft: "" };
  }
  if (params.draft.length === 0) {
    return { sequence: null, nextCtrlArmed: false, nextDraft: "" };
  }
  if (params.ctrlArmed && params.draft.length === 1) {
    const ctrlByte = toControlByte(params.draft);
    if (ctrlByte !== null) {
      return { sequence: ctrlByte, nextCtrlArmed: false, nextDraft: "" };
    }
  }
  return {
    sequence: `${params.draft}\r`,
    nextCtrlArmed: false,
    nextDraft: "",
  };
}

/**
 * Handles tapping a special accessory key (Enter, Esc, Tab, Ctrl-C, arrows).
 * Resets `ctrlArmed` and suppresses dispatch when locked.
 */
export function handleSpecialKeyPress(params: {
  enabled: boolean;
  seq: string;
  draft: string;
}): AccessoryDispatchResult {
  if (!params.enabled) {
    return { sequence: null, nextCtrlArmed: false, nextDraft: params.draft };
  }
  return {
    sequence: params.seq,
    nextCtrlArmed: false,
    nextDraft: params.draft,
  };
}
