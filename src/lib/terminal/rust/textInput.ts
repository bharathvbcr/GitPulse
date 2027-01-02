// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Keys, dead keys and IMEs, through a hidden textarea.
 *
 * The rules are xterm.js 6.1's (`CoreBrowserTerminal._keyDown`, `_keyPress`,
 * `_inputEvent`, `CompositionHelper`), because `eraseGuard.ts` runs ahead of
 * them on the same events and predicts what they do: a keydown that is sent is
 * cancelled; capitals, space and composed characters are left to the keypress,
 * whose character is the one Caps Lock and the layout really produced.
 *
 * Which bytes a key becomes is not decided here: Rust encodes it.
 */
import { xtermCommitsKeydown } from "../eraseGuard";

export interface TextInputDeps {
  textarea: HTMLTextAreaElement;
  /** Shows the text being composed, over the cursor. */
  preedit: HTMLElement;
  /** Characters to send as they are. */
  text(text: string): void;
  /** A key Rust encodes. `eventType` is 1 (press), 2 (repeat), or 3 (release). */
  key(event: KeyboardEvent, eventType?: 1 | 2 | 3): void;
  /** False: the app took the key. */
  allow(event: KeyboardEvent): boolean;
  /** Shift+PageUp and Shift+PageDown turn pages of history. */
  page(direction: -1 | 1): void;
  selectAll(): void;
  metaIsAlt(): boolean;
  /** Active Kitty keyboard protocol flags (0 when inactive). */
  kittyFlags?: () => number;
  /** Active xterm `modifyOtherKeys` mode (0, 1, or 2). */
  modifyOtherKeys?: () => number;
  mac: boolean;
}

const CTRL_SHIFT_CODES = new Set(["Minus", "Digit2", "Digit6"]);
const NAMED = /^(?:Enter|Tab|Escape|Backspace|Delete|Insert|Arrow(?:Up|Down|Left|Right)|Home|End|PageUp|PageDown|F\d{1,2})$/;
const MODIFIERS = new Set(["Shift", "Control", "Alt", "Meta", "CapsLock", "AltGraph", "Fn", "NumLock", "ScrollLock"]);
const KITTY_REPORT_MODIFIERS = new Set(["Shift", "Control", "Alt", "Meta", "CapsLock", "NumLock", "ScrollLock"]);

/** Option on a Mac without Option-as-Meta, or AltGr elsewhere: it picks a character, it is not a modifier. */
export function isThirdLevelShift(event: KeyboardEvent, mac: boolean, metaIsAlt: boolean): boolean {
  const third = (mac && !metaIsAlt && event.altKey && !event.ctrlKey && !event.metaKey)
    || (!mac && event.altKey && event.ctrlKey && !event.metaKey)
    || (!mac && event.getModifierState?.("AltGraph"));
  // A keypress is always a character; a keydown only when it is not a named key.
  return event.type === "keypress" ? third : third && event.key.length === 1;
}

/** Whether Rust has bytes for this keydown, so it is sent and cancelled here. */
export function terminalTakesKeydown(
  event: KeyboardEvent,
  mac: boolean,
  metaIsAlt: boolean,
  kittyFlags = 0,
  modifyOtherKeys = 0,
): boolean {
  if (event.isComposing || event.keyCode === 229 || event.key === "AltGraph") return false;
  const reportAll = (kittyFlags & 8) !== 0;
  if (reportAll) {
    if (event.key === "Dead") return false;
    if (KITTY_REPORT_MODIFIERS.has(event.key)) return true;
    if (event.metaKey) return NAMED.test(event.key) && event.key !== "Enter" && event.key !== "Tab";
    if (NAMED.test(event.key) || event.key.length === 1) return true;
    return false;
  }
  if (isThirdLevelShift(event, mac, metaIsAlt)) return false;
  if (event.metaKey) return NAMED.test(event.key) && event.key !== "Enter" && event.key !== "Tab";
  if (NAMED.test(event.key) || xtermCommitsKeydown(event)) return true;
  if (event.altKey && (!mac || metaIsAlt)) return event.key.length === 1 || (event.key === "Dead" && event.code.startsWith("Key"));
  if (kittyFlags !== 0 || modifyOtherKeys !== 0) {
    if (event.ctrlKey && event.key.length === 1) return true;
    if (modifyOtherKeys === 2 && event.shiftKey && event.key === " ") return true;
  }
  return event.ctrlKey && event.shiftKey && CTRL_SHIFT_CODES.has(event.code);
}

export function attachTextInput(deps: TextInputDeps): () => void {
  const { textarea, preedit } = deps;
  let composing = false;
  let sending = false;
  let from = 0;
  let to = 0;
  let suffix = "";
  let already = "";
  let change: ReturnType<typeof setTimeout> | undefined;
  let deadKey = false;
  let keydownSeen = false;
  let keypressSent = false;

  /** `now`: a key arrived before the compositionend, so the text must go ahead of it. */
  function finish(now: boolean) {
    preedit.classList.remove("active");
    composing = false;
    if (now) {
      sending = false;
      const text = textarea.value.slice(from, to);
      if (text) deps.text(text);
      return;
    }
    sending = true;
    const begin = from;
    const tail = suffix;
    // The textarea takes the final text after this event; Korean may move its last consonant on.
    setTimeout(() => {
      if (!sending) return;
      sending = false;
      const { value } = textarea;
      const start = begin + already.length;
      const end = composing ? from : tail && value.endsWith(tail) ? value.length - tail.length : value.length;
      const text = value.slice(start, Math.max(start, end));
      if (text) deps.text(text);
    }, 0);
  }

  /** keyCode 229 outside a composition: digits and punctuation typed with an IME on. */
  function readChange() {
    if (change !== undefined) return;
    const before = textarea.value;
    change = setTimeout(() => {
      change = undefined;
      if (composing) return;
      const after = textarea.value;
      already = after.replace(before, "");
      if (after.length > before.length) deps.text(already);
      else if (after.length < before.length) deps.text("\x7f");
      else if (after !== before) deps.text(after);
    }, 0);
  }

  function onKeydown(event: KeyboardEvent) {
    keypressSent = false;
    if (!MODIFIERS.has(event.key)) keydownSeen = true;
    if (!deps.allow(event)) return;
    const metaIsAlt = deps.metaIsAlt();
    if (!(deps.mac && metaIsAlt && event.altKey)) {
      if (composing || sending) {
        if ([16, 17, 18, 20, 229].includes(event.keyCode)) return;
        finish(true);
      }
      if (event.keyCode === 229) { readChange(); return; }
      if (event.key === "Dead" || event.key === "AltGraph") deadKey = true;
    }
    const cancel = () => { event.preventDefault(); event.stopPropagation(); };
    if (event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey && (event.key === "PageUp" || event.key === "PageDown")) {
      deps.page(event.key === "PageUp" ? -1 : 1);
      cancel();
      return;
    }
    if (deps.mac && event.metaKey && !event.altKey && !event.ctrlKey && !event.shiftKey && event.key.toLowerCase() === "a") {
      deps.selectAll();
      cancel();
      return;
    }
    if (!terminalTakesKeydown(event, deps.mac, metaIsAlt, deps.kittyFlags?.() ?? 0, deps.modifyOtherKeys?.() ?? 0)) return;
    if (deadKey && event.key !== "Dead") { deadKey = false; return; }
    if (event.key === "Enter" || (event.ctrlKey && event.key === "c")) textarea.value = "";
    deps.key(event, event.repeat ? 2 : 1);
    cancel();
  }

  function onKeyup(event: KeyboardEvent) {
    keydownSeen = false;
    const kittyFlags = deps.kittyFlags?.() ?? 0;
    if ((kittyFlags & 2) === 0) return;
    if (composing || sending || event.isComposing || event.keyCode === 229 || deadKey || event.key === "Dead" || event.key === "AltGraph") return;
    if (!deps.allow(event)) return;
    deps.key(event, 3);
  }

  function onKeypress(event: KeyboardEvent) {
    if (!deps.allow(event)) return;
    const code = event.charCode;
    if (!code || ((event.altKey || event.ctrlKey || event.metaKey) && !isThirdLevelShift(event, deps.mac, deps.metaIsAlt()))) return;
    deps.text(String.fromCodePoint(code));
    keypressSent = true;
    deadKey = false;
    event.preventDefault();
    event.stopPropagation();
  }

  /** Dictation, the emoji picker, an accessibility tool: an insert no key announced. */
  function onInput(event: Event) {
    const { data, inputType, composed } = event as InputEvent;
    if (!data || inputType !== "insertText" || (composed && keydownSeen) || keypressSent) return;
    deadKey = false;
    deps.text(data);
    event.preventDefault();
    event.stopPropagation();
  }

  function onStart() {
    composing = true;
    const start = textarea.selectionStart ?? textarea.value.length;
    const end = textarea.selectionEnd ?? start;
    from = Math.min(start, end);
    to = Math.max(start, end);
    suffix = textarea.value.slice(to);
    already = "";
    preedit.textContent = "";
    preedit.classList.add("active");
  }

  function onUpdate(event: CompositionEvent) {
    preedit.textContent = event.data;
    setTimeout(() => { to = Math.max(from, textarea.selectionEnd ?? textarea.value.length); }, 0);
  }

  const listeners: [string, (event: never) => void][] = [
    ["keydown", onKeydown], ["keypress", onKeypress], ["input", onInput],
    ["keyup", onKeyup],
    ["compositionstart", onStart], ["compositionupdate", onUpdate], ["compositionend", () => finish(false)],
  ];
  // Capture, as xterm binds them: the session's own capture listener on the host still runs first.
  for (const [type, run] of listeners) textarea.addEventListener(type, run as EventListener, true);
  return () => {
    clearTimeout(change);
    for (const [type, run] of listeners) textarea.removeEventListener(type, run as EventListener, true);
  };
}
