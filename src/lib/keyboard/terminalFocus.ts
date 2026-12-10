/**
 * Which keystrokes belong to the shell rather than to the app.
 *
 * A terminal is a program that reads Control chords: Ctrl+K kills to the end
 * of the line in every readline and zle, Ctrl+R searches history, Ctrl+U
 * kills the line. An app-wide listener that claims one of them in the capture
 * phase takes it from the shell for as long as the app runs — the palette's
 * Ctrl+K did exactly that once it had been opened once.
 *
 * Command (macOS) chords stay the app's; a shell never sees them anyway.
 */

/** Duck-typed: `instanceof Node` throws where tests run without a DOM. */
function closestOf(target: unknown): ((selector: string) => unknown) | null {
  if (!target || typeof target !== "object") return null;
  const closest = (target as { closest?: unknown }).closest;
  return typeof closest === "function" ? (closest as (selector: string) => unknown).bind(target) : null;
}

/** The event is aimed at a live terminal's input (xterm's helper textarea or the grid). */
export function isTerminalKeyTarget(target: unknown): boolean {
  const closest = closestOf(target);
  if (!closest) return false;
  return closest("[data-terminal-session] .xterm") !== null;
}

/** A plain Control chord typed into a terminal: the shell's, not the app's. */
export function shellOwnsKey(event: {
  target?: unknown;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey?: boolean;
}): boolean {
  return event.ctrlKey && !event.metaKey && isTerminalKeyTarget(event.target);
}

/**
 * Focus is in a text field outside `host`: a rename box, a search field.
 * Pulling it into a terminal there would split the word being typed.
 */
export function isEditingElsewhere(active: unknown, host: unknown): boolean {
  if (!active || typeof active !== "object") return false;
  const element = active as { tagName?: unknown; isContentEditable?: unknown };
  const tag = typeof element.tagName === "string" ? element.tagName.toUpperCase() : "";
  const editable = tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || element.isContentEditable === true;
  if (!editable) return false;
  const contains = host && typeof host === "object" ? (host as { contains?: unknown }).contains : undefined;
  return !(typeof contains === "function" && (contains as (node: unknown) => boolean).call(host, active));
}

export interface FocusEventTargetLike {
  addEventListener(type: string, listener: (event: unknown) => void, options?: boolean | AddEventListenerOptions): void;
  removeEventListener(type: string, listener: (event: unknown) => void, options?: boolean | EventListenerOptions): void;
}

export interface TerminalFocusBridge {
  /** Updates whether the terminal dock is currently open; closing forces focus off. */
  setDockOpen(open: boolean): void;
  /** Removes listeners and resumes native accelerators if currently suspended. */
  dispose(): void;
}

/**
 * Mirrors DOM terminal focus to the desktop backend so Windows and Linux can
 * suspend native menu accelerator interception (`TranslateAcceleratorW` / GTK
 * `AccelGroup`) while the integrated terminal has focus, without rebuilding
 * the native menu tree.
 *
 * Race-window note: DOM `focusin` fires synchronously in the webview, whereas
 * `onChange` dispatches an async Tauri IPC invoke to Rust. A keystroke pressed
 * in the sub-millisecond window before Rust processes `cmd_set_terminal_focus`
 * could still hit the OS hook; capturing `focusin` in the capture phase and
 * updating an atomic flag directly in Rust (without `menu_state` locks) keeps
 * that window minimal.
 */
export function createTerminalFocusBridge(options: {
  doc: FocusEventTargetLike;
  win: FocusEventTargetLike;
  onChange: (focused: boolean) => void;
  initialDockOpen?: boolean;
}): TerminalFocusBridge {
  let dockOpen = options.initialDockOpen ?? true;
  let lastReported = false;
  let disposed = false;

  const report = (next: boolean) => {
    const effective = dockOpen && next;
    if (effective === lastReported) return;
    lastReported = effective;
    options.onChange(effective);
  };

  const onFocusIn = (event: unknown) => {
    if (disposed) return;
    const target = event && typeof event === "object" ? (event as { target?: unknown }).target : null;
    report(isTerminalKeyTarget(target));
  };

  const onFocusOut = (event: unknown) => {
    if (disposed) return;
    const related =
      event && typeof event === "object" ? (event as { relatedTarget?: unknown }).relatedTarget : null;
    report(isTerminalKeyTarget(related));
  };

  const onWindowBlur = () => {
    if (disposed) return;
    report(false);
  };

  options.doc.addEventListener("focusin", onFocusIn, true);
  options.doc.addEventListener("focusout", onFocusOut, true);
  options.win.addEventListener("blur", onWindowBlur);

  return {
    setDockOpen(open: boolean) {
      dockOpen = open;
      if (!open) report(false);
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      options.doc.removeEventListener("focusin", onFocusIn, true);
      options.doc.removeEventListener("focusout", onFocusOut, true);
      options.win.removeEventListener("blur", onWindowBlur);
      if (lastReported) {
        lastReported = false;
        options.onChange(false);
      }
    },
  };
}

