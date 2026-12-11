import { get, writable } from "svelte/store";
import { diagnostics } from "../diagnostics/diagnostics";
import { describeError } from "../ui/copy/describeFailure";

export interface PromptBaseOptions {
  title: string;
  /** Body text. Newlines render as line breaks (branch-name lists etc.). */
  message?: string;
  confirmLabel?: string;
  cancelLabel?: string;
}

export interface TextPromptOptions extends PromptBaseOptions {
  mode?: "text";
  placeholder?: string;
  initialValue?: string;
  /**
   * Judges the answer when the person submits. A message keeps the dialog open
   * and shows it under the field; null accepts. Not consulted on cancel.
   */
  validate?: (value: string) => string | null;
  /** Shown under the field when the dialog opens, e.g. a refusal from the host for the name just typed. */
  error?: string;
}

export interface ConfirmPromptOptions extends PromptBaseOptions {
  mode: "confirm";
  /** Danger confirm (delete). The confirm control uses the danger button. */
  destructive?: boolean;
  /**
   * A third answer beside confirm and cancel, shown as a danger button when
   * set (see {@link askChoice}). Plain confirms never show it.
   */
  alternateLabel?: string;
}

export type PromptOptions = TextPromptOptions | ConfirmPromptOptions;

export type PromptResult = string | boolean | null;

export type PromptFallbackAdapter = (
  options: PromptOptions,
) => PromptResult | Promise<PromptResult>;

export interface NativeConfirmCapabilities {
  /** Whether desktop capabilities explicitly permit a native confirmation dialog. */
  allowNativeConfirm?: boolean;
  /**
   * Optional native confirmation bridge (for example a Tauri dialog command).
   * Never supply `window.confirm` or `window.prompt`: WKWebView silently no-ops
   * them.
   */
  nativeConfirm?: (options: ConfirmPromptOptions) => boolean | Promise<boolean>;
}

interface PendingPrompt {
  options: PromptOptions;
  resolve: (value: PromptResult) => void;
}

/** The currently shown prompt, if any. Rendered once by PromptModal.svelte. */
export const promptState = writable<PendingPrompt | null>(null);

/** Whether a prompt is open right now. */
export function isPromptOpen(): boolean {
  return get(promptState) !== null;
}

/** The open prompt's `validate` refusal, shown under its field; null when none. */
export const promptError = writable<string | null>(null);

const mountedPromptHosts = new Set<symbol>();

/**
 * Builds a fail-safe prompt fallback adapter for windows with no mounted
 * `PromptModal` host.
 *
 * Text and three-way choice prompts always cancel safely with a diagnostic
 * warning. Plain confirmations cancel safely by default, or delegate to an
 * explicitly permitted native confirmation bridge when desktop capabilities
 * allow it. `window.prompt` and `window.confirm` are never used because
 * WKWebView silently no-ops them.
 */
export function createPromptFallbackAdapter(
  capabilities: NativeConfirmCapabilities = {},
): PromptFallbackAdapter {
  return async (options: PromptOptions): Promise<PromptResult> => {
    if (options.mode !== "confirm") {
      diagnostics.warn(
        "modal:fallback",
        `Cancelled text prompt "${options.title}" because no PromptModal host is mounted.`,
      );
      return null;
    }

    if (
      !options.alternateLabel &&
      capabilities.allowNativeConfirm &&
      typeof capabilities.nativeConfirm === "function"
    ) {
      diagnostics.warn(
        "modal:fallback",
        `Delegated confirm prompt "${options.title}" to native fallback because no PromptModal host is mounted.`,
      );
      try {
        return Boolean(await capabilities.nativeConfirm(options));
      } catch (err: unknown) {
        diagnostics.warn(
          "modal:fallback",
          `Native confirm fallback failed for "${options.title}": ${describeError(err, "modal")}`,
        );
        return null;
      }
    }

    const kind = options.alternateLabel ? "choice" : "confirm";
    diagnostics.warn(
      "modal:fallback",
      `Cancelled ${kind} prompt "${options.title}" because no PromptModal host is mounted.`,
    );
    return null;
  };
}

const defaultFallbackAdapter: PromptFallbackAdapter = createPromptFallbackAdapter();
let activeFallbackAdapter: PromptFallbackAdapter = defaultFallbackAdapter;

async function invokeFallback(options: PromptOptions): Promise<PromptResult> {
  try {
    return await activeFallbackAdapter(options);
  } catch (err: unknown) {
    diagnostics.warn(
      "modal:fallback",
      `Prompt fallback threw for "${options.title}": ${describeError(err, "modal")}`,
    );
    return null;
  }
}

/** Whether at least one `PromptModal` host is currently mounted and registered. */
export function hasPromptHost(): boolean {
  return mountedPromptHosts.size > 0;
}

/**
 * Registers an active `PromptModal` host and returns an idempotent unregister
 * callback. If the last host unregisters while a prompt is pending (for
 * example after a render crash inside `<svelte:boundary>`), the pending prompt
 * is settled immediately through the active fallback adapter instead of hanging.
 */
export function registerPromptHost(): () => void {
  const token = Symbol("prompt-host");
  mountedPromptHosts.add(token);
  return () => {
    if (!mountedPromptHosts.delete(token)) return;
    if (mountedPromptHosts.size === 0) {
      const orphaned = takePending();
      if (orphaned) {
        void invokeFallback(orphaned.options).then((result) => orphaned.resolve(result));
      }
    }
  };
}

/**
 * Registers a custom fallback adapter used when prompts are requested with zero
 * mounted `PromptModal` hosts. Pass `null` to restore the default fail-safe
 * adapter. Returns a cleanup function that restores the previous adapter if
 * this registration is still active.
 */
export function registerPromptFallback(adapter: PromptFallbackAdapter | null): () => void {
  const previous = activeFallbackAdapter;
  const next = adapter ?? defaultFallbackAdapter;
  activeFallbackAdapter = next;
  return () => {
    if (activeFallbackAdapter === next) {
      activeFallbackAdapter = previous;
    }
  };
}

/**
 * window.prompt / window.confirm return undefined / null under WKWebView,
 * silently no-oping branch create/rename/delete. These helpers promise the
 * answer from an in-app dialog instead.
 */
function takePending(): PendingPrompt | null {
  const current = get(promptState);
  if (current) promptState.set(null);
  promptError.set(null);
  return current;
}

function begin(options: PromptOptions): Promise<PromptResult> {
  // One prompt at a time: a newer request retires the previous one as
  // cancelled so its awaiter never hangs.
  takePending()?.resolve(null);
  if (mountedPromptHosts.size === 0) {
    return invokeFallback(options);
  }
  return new Promise((resolve) => {
    promptState.set({ options, resolve });
  });
}

/** Resolves with the trimmed-free raw string, or null on cancel/Escape/backdrop. */
export function askText(options: Omit<TextPromptOptions, "mode">): Promise<string | null> {
  return begin({ ...options, mode: "text" }).then((value) =>
    typeof value === "string" ? value : null
  );
}

/** Resolves true only on explicit confirm; cancel/Escape/backdrop resolve false. */
export function askConfirm(options: Omit<ConfirmPromptOptions, "mode">): Promise<boolean> {
  return begin({ ...options, mode: "confirm" }).then((value) => value === true);
}

/** What an alternate press completes a prompt with. */
export const ALTERNATE_ANSWER = "alternate";

/**
 * A confirm with a third way out: `"confirm"`, `"alternate"`, or `null` on
 * cancel/Escape/backdrop. For a question whose two answers both proceed, such
 * as quitting with terminals that can be left running or stopped.
 */
export function askChoice(
  options: Omit<ConfirmPromptOptions, "mode" | "alternateLabel"> & { alternateLabel: string },
): Promise<"confirm" | "alternate" | null> {
  return begin({ ...options, mode: "confirm" }).then((value) =>
    value === true ? "confirm" : value === ALTERNATE_ANSWER ? "alternate" : null
  );
}

/**
 * Completes the open prompt with the user's answer (a string, boolean, or
 * null). A text answer its `validate` refuses does not complete it: the
 * refusal is published on [`promptError`] and the prompt stays open.
 */
export function completePrompt(value: string | boolean | null): void {
  const current = get(promptState);
  if (current && typeof value === "string" && current.options.mode === "text") {
    // A validator that throws is a refusal too, shown in the prompt: letting it
    // escape would leave the prompt open with the tab guard armed and nothing
    // on screen saying why.
    let problem: string | null;
    try {
      problem = current.options.validate?.(value) ?? null;
    } catch (err: unknown) {
      problem = `This answer couldn't be checked: ${describeError(err, "modal")}`;
    }
    if (problem !== null) {
      promptError.set(problem);
      return;
    }
  }
  takePending()?.resolve(value);
}

/** Cancels the open prompt (Escape key or backdrop click). */
export function cancelPrompt(): void {
  completePrompt(null);
}
