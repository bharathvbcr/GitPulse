// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable } from "svelte/store";
import { isResumableSessionRef, isSessionId, launcherLabel, normalizePaneFilePath, type CustomLauncherRef, type LauncherKind, type ResumeLaunch, type SessionKind, type TabKind } from "./tabs";
import { PERMISSION_LABELS, PERMISSION_MODES, type PermissionMode } from "./agentDefaults";
import type { TerminalSpawned } from "./runResult";
import { rememberRunnerSession } from "./runnerSessions";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { AGENT_PROMPT_MAX_BYTES } from "./agentPromptText";
import { isCaseInsensitiveFs, sameRepo, type PathIdentityOptions } from "../repos/paths";
import { TERMINAL_SESSION_PENDING } from "./sessionMessages";
import { formatError } from "../ui/formatError";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
import { requestRepositoryTrust } from "../repos/repositoryTrust";
import { agentProvider, type AgentProvider } from "./hostedAgent";

export type PromptLauncher = Extract<LauncherKind, "claude" | "codex" | "grok" | "agy">;

/** The one text a canceled terminal start carries, so a caller that passes it on and a test that checks it cannot drift. */
export const TERMINAL_SESSION_CANCELED = "Terminal session canceled";

/** What a session start says when the person did not trust the repository: nothing was started. */
export const TERMINAL_NOT_TRUSTED = "Not trusted, so nothing was started.";

/**
 * What a terminal launch is for, when that changes the model it starts on
 * (`purpose` of `cmd_terminal_spawn`, judged by the backend). Only a commit
 * today; it selects the model and nothing else.
 */
export type LaunchPurpose = "commit";

export const PROMPT_LAUNCHERS: readonly PromptLauncher[] = ["claude", "codex", "grok", "agy"];

export function isPromptLauncher(value: unknown): value is PromptLauncher {
  return PROMPT_LAUNCHERS.some((launcher) => launcher === value);
}

/*
 * The notification flags that make an agent CLI speak to this terminal are
 * not here. They are `terminal_command::notify_flags` in the backend, added
 * at spawn for a plain agent tab and for a task attempt alike: a copy here
 * reached only the tabs this file launches, so every task attempt — which
 * never passes through it — waited on a permission prompt in silence.
 */

/** Interactive CLIs that accept an initial prompt. No shell interpolation. */
export function agentPromptArgs(launcher: SessionKind, prompt?: string): string[] | null {
  if (prompt === undefined) return null;
  if (!isPromptLauncher(launcher)) {
    throw new Error("Initial prompts require Claude Code, Codex, Grok, or Antigravity");
  }
  if (!prompt.trim() || prompt.includes("\0") || new TextEncoder().encode(prompt).length > AGENT_PROMPT_MAX_BYTES) {
    throw new Error("Agent prompt must be nonempty, contain no NUL, and fit within 16000 bytes");
  }
  // Antigravity reads prompts only from `--prompt-interactive` / `--print`, never positionally.
  if (launcher === "agy") return ["--prompt-interactive", prompt];
  return ["--", prompt];
}

/**
 * Prompt arguments that accompany a typed `resume: { session_id, fork }`
 * request to `cmd_terminal_spawn` (`S2-07`: the Rust owner `terminal_command::resume`
 * builds `--resume` / `--conversation` / `--continue`, never the frontend).
 */
export function resumeArgs(sessionId: string, prompt?: string, provider: AgentProvider = "claude"): string[] {
  if (!isResumableSessionRef(sessionId, provider)) {
    throw new Error("Only a Claude Code, Codex or Antigravity conversation with a valid session id can be resumed.");
  }
  return [...(agentPromptArgs(provider, prompt) ?? [])];
}

interface LaunchRequest {
  repoPath: string;
  /**
   * Any launcher, not only the two that accept a prompt.
   *
   * Widened so "start a shell here" uses this one channel rather than a
   * fourth request store beside it: the panel already knows how to claim a
   * request, open a tab and report capacity refusals, and `agentPromptArgs`
   * already returns "no arguments" for a promptless launch of any kind.
   */
  launcher: TabKind | "reference";
  /**
   * Text to type into the panel's recipient session (`requestReference`), not
   * a session to open. The panel's own checkout is `repoPath`; `referenceCheckout`
   * is the checkout of the file the text is about, which leads the recipient choice.
   */
  reference?: string;
  referenceCheckout?: string;
  /** `reference` holds text strangers wrote, so only an agent's tab may take it. */
  referenceUntrusted?: true;
  /** Absolute paths to type instead of `reference`, quoted by the session that takes them (`requestPaths`). */
  referencePaths?: string[];
  /** Absent for a plain session; a literal CLI argument when present. */
  prompt?: string;
  /** A browser session's first address (`requestBrowser`); absent otherwise. */
  url?: string;
  /** A file pane's repository-relative path and optional reveal coordinates (`requestFile`). */
  filePath?: string;
  fileOpenMode?: "tab" | "split";
  fileFocus?: boolean;
  /** The worktree `filePath` is in, when that is not the panel's own checkout. */
  fileCheckout?: string;
  /** Keep the pane on this file (a double-click) rather than open a preview. */
  fileKeep?: boolean;
  line?: number | null;
  column?: number | null;
  /** Pre-arms quiescent peer auto-wake on unattended kickoff launches. */
  autoWake?: boolean;
  /** Typed resume or fork-resume launch metadata (`--fork-session`). */
  resume?: ResumeLaunch;
  /** Optional custom tab label when opening this requested session. */
  name?: string;
  /** What the launch is for; selects the model it starts on and nothing else. */
  purpose?: LaunchPurpose;
  /** The permission mode the tab starts in instead of the person's own default for its agent. */
  permissionMode?: PermissionMode;
  /** The kickoff the session is for, sent back with its spawn. */
  kickoffId?: string;
  /** The saved launcher a `shell` launch runs instead of the login shell. */
  customLauncher?: CustomLauncherRef;
  /** A session already started, with its output already bound on the PTY bus, to show in a tab (`requestAttach`). */
  attachTerminal?: TerminalSpawned;
  /** The ended tab `attachTerminal`'s tab takes the place of. */
  replacesTabId?: string;
  complete(error?: string): void;
}

interface AgentTerminal {
  id: string;
  repoPath: string;
  launcher: PromptLauncher;
  status: string;
  reveal(): void;
}

/** What the launch channel needs from outside itself. */
export interface LaunchRequestDeps {
  /**
   * Makes sure a person's approval covers `repoPath` before a session that runs
   * its code is started there: resolves to the canonical path once it does, and
   * null when it does not and the person declined. A checkout with any person's
   * approval (including an older one that does not yet reach its sibling
   * worktrees) answers at once, so this is one read for a launch that was
   * already trusted; the extension is never offered here.
   *
   * Absent means the channel asks nothing, which is for tests of the channel
   * itself; the app's own channel always passes it.
   */
  ensureTrusted?: (repoPath: string) => Promise<string | null>;
}

/** A bounded handoff to a lazily mounted terminal panel, consumed exactly once. */
export function createTerminalLaunchRequests(deps: LaunchRequestDeps = {}) {
  const store = writable<LaunchRequest | null>(null);
  // Tab references outlive a finished PTY, so its transcript remains reachable.
  // The process registry releases capacity on exit and cannot own this history.
  const sessions = writable<AgentTerminal[]>([]);
  let pending: LaunchRequest | null = null;
  let busy = false;
  // Launches whose trust question is still open. Every caller requests first
  // and shows the dock second, and a panel mounted in between decides from
  // `awaiting` whether a launch will open its first tab: without this marker a
  // launch held at the question was invisible to it, so the panel opened a
  // shell of its own beside the requested session (or, after a decline, a
  // shell the backend then refused).
  const awaitingTrust: string[] = [];

  /** Hands one launch to the panel for `fields.repoPath`; resolves once it is claimed and opened. */
  function enqueue(
    fields: Omit<LaunchRequest, "complete">,
    signal?: AbortSignal,
    timeoutMessage = "The terminal did not open. Try again or copy the prompt.",
  ): Promise<void> {
    if (!fields.repoPath.trim()) return Promise.reject(new Error("Open a repository before starting a terminal session"));
    if (signal?.aborted) return Promise.reject(new Error(TERMINAL_SESSION_CANCELED));
    if (busy) return Promise.reject(new Error(TERMINAL_SESSION_PENDING));
    return new Promise<void>((resolve, reject) => {
      busy = true;
      let settled = false;
      const complete = (error?: string) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        signal?.removeEventListener("abort", abort);
        pending = null;
        busy = false;
        store.set(null);
        if (error) reject(new Error(error));
        else resolve();
      };
      const abort = () => complete(TERMINAL_SESSION_CANCELED);
      const timer = setTimeout(() => complete(timeoutMessage), 10000);
      signal?.addEventListener("abort", abort, { once: true });
      pending = { ...fields, complete };
      store.set(pending);
    });
  }

  return {
    subscribe: store.subscribe,
    sessions: { subscribe: sessions.subscribe },
    remember(session: AgentTerminal) {
      sessions.update(rows => [...rows.filter(row => row.id !== session.id), session].slice(-16));
    },
    update(id: string, status: string) {
      sessions.update(rows => rows.map(row => row.id === id ? { ...row, status } : row));
    },
    forget(id: string) {
      sessions.update(rows => rows.filter(row => row.id !== id));
    },
    async request(
      repoPath: string,
      launcher: SessionKind,
      prompt?: string,
      signal?: AbortSignal,
      options?: { autoWake?: boolean; resume?: ResumeLaunch; name?: string; purpose?: LaunchPurpose; permissionMode?: PermissionMode; holdMode?: boolean; kickoffId?: string; customLauncher?: CustomLauncherRef },
    ): Promise<void> {
      // Validates here, at the boundary, so a bad prompt is refused before a
      // panel is asked to open a tab for it. A promptless launch returns null
      // for every launcher, which is what makes "new shell" fit this channel.
      agentPromptArgs(launcher, prompt);
      if (options?.customLauncher && launcher !== "shell") {
        throw new Error("A custom launcher takes the place of a shell, not of another launcher.");
      }
      if (options?.resume) {
        if (options.resume.fork) {
          if (launcher !== "claude" || !isSessionId(options.resume.sessionId)) {
            throw new Error("Forking a conversation requires Claude Code with a valid session UUID.");
          }
        } else if (
          !agentProvider(launcher)
          || !isResumableSessionRef(options.resume.sessionId, launcher)
        ) {
          throw new Error("Only a Claude Code, Codex or Antigravity conversation with a valid session id can be resumed.");
        }
      }
      // The one place every session start passes (palette, shortcuts, the pill,
      // Mavi, an agent's kickoff; task attempts spawn through the workbench
      // and are covered in taskTerminal), so it is the one place that
      // asks. A terminal, an agent or a script runs the repository's own code,
      // which an inert repository (Git and read tools only) does not allow
      // without an approval. Asking here, before a panel is handed anything,
      // means a declined prompt starts nothing; waiting for the backend to
      // refuse instead left a red line naming the very app the person was in.
      // A browser pane runs nothing of the repository's, so it never asks.
      if (deps.ensureTrusted && repoPath.trim() && launcher !== "browser") {
        if (signal?.aborted) throw new Error(TERMINAL_SESSION_CANCELED);
        awaitingTrust.push(repoPath);
        let trusted: string | null;
        try {
          trusted = await deps.ensureTrusted(repoPath);
        } finally {
          awaitingTrust.splice(awaitingTrust.indexOf(repoPath), 1);
        }
        if (trusted === null) throw new Error(TERMINAL_NOT_TRUSTED);
      }
      const trimmedName = options?.name?.trim();
      return enqueue(
        {
          repoPath,
          launcher,
          prompt,
          ...(options?.autoWake ? { autoWake: true } : {}),
          ...(options?.resume ? { resume: { ...options.resume } } : {}),
          ...(trimmedName ? { name: trimmedName } : {}),
          ...(options?.purpose ? { purpose: options.purpose } : {}),
          // A kickoff's mode decides nothing unless the app decided on it: the
          // tab otherwise starts in the person's own default.
          ...(options?.holdMode && options.permissionMode ? { permissionMode: options.permissionMode } : {}),
          ...(options?.kickoffId ? { kickoffId: options.kickoffId } : {}),
          ...(options?.customLauncher ? { customLauncher: { ...options.customLauncher } } : {}),
        },
        signal,
      );
    },
    /**
     * A tab in `repoPath`'s dock on a session that is already running and whose
     * output is already bound on the PTY bus (one `RunnersPanel` started or
     * reconnected). It starts nothing of the repository's, so it does not ask
     * for trust.
     */
    async requestAttach(
      repoPath: string,
      options: {
        terminal: TerminalSpawned;
        launcher?: LauncherKind;
        title?: string;
        /** The runner session the terminal shows, kept so its tab can reconnect it. */
        runnerSessionId?: string;
        /** An ended tab this one takes the place of. */
        replacesTabId?: string;
      },
      signal?: AbortSignal,
    ): Promise<void> {
      if (!options.terminal.id.trim()) throw new Error("A terminal tab needs the session it is to show.");
      if (options.runnerSessionId) rememberRunnerSession(options.terminal.id, options.runnerSessionId);
      const trimmedTitle = options.title?.trim();
      return enqueue(
        {
          repoPath,
          launcher: options.launcher ?? "shell",
          attachTerminal: options.terminal,
          ...(options.replacesTabId ? { replacesTabId: options.replacesTabId } : {}),
          ...(trimmedTitle ? { name: trimmedTitle } : {}),
        },
        signal,
      );
    },
    /**
     * A browser session on `url` in `repoPath`'s dock: a session already on
     * that address is brought forward and reloaded, otherwise a tab opens on
     * it. The address is judged again by the backend, which only loads
     * loopback ones.
     */
    async requestBrowser(repoPath: string, url: string, signal?: AbortSignal): Promise<void> {
      if (!url.trim() || url.length > 2048) throw new Error("A browser session needs an address of at most 2048 characters");
      return enqueue({ repoPath, launcher: "browser", url: url.trim() }, signal);
    },
    /**
     * Opens or reuses a `TerminalFilePane` on `filePath` in `repoPath`'s
     * terminal dock (either in a side-by-side split or a standalone `Files` tab),
     * optionally scrolling to 1-based `line` / `column`.
     */
    async requestFile(
      repoPath: string,
      filePath: string,
      line?: number | null,
      column?: number | null,
      signal?: AbortSignal,
      options?: { mode?: "tab" | "split"; focus?: boolean; keep?: boolean; checkout?: string },
    ): Promise<void> {
      const cleanPath = normalizePaneFilePath(filePath);
      if (!cleanPath) {
        throw new Error("A terminal file pane requires a valid repository-relative path");
      }
      return enqueue(
        {
          repoPath,
          launcher: "file",
          filePath: cleanPath,
          line: line ?? null,
          column: column ?? null,
          ...(options?.mode ? { fileOpenMode: options.mode } : {}),
          ...(options?.focus !== undefined ? { fileFocus: options.focus } : {}),
          ...(options?.keep ? { fileKeep: true } : {}),
          ...(options?.checkout ? { fileCheckout: options.checkout } : {}),
        },
        signal,
        "The dock did not open the file in time. Try again.",
      );
    },
    /**
     * Types `reference` (a `@path#Lx-Ly` mention or a composed block) into the
     * session `repoPath`'s terminal panel would send it to, unsubmitted. Resolves
     * once the panel has inserted it; rejects with the reason when no session
     * could take it, the panel never claimed it, or `signal` aborted. `checkout`
     * is the checkout of the file the text is about. `untrusted` marks text
     * strangers wrote (a GitHub comment, a CI log): it goes to an agent's tab or nowhere,
     * because in a plain shell a line of it could run.
     */
    async requestReference(
      repoPath: string,
      reference: string,
      checkout: string,
      signal?: AbortSignal,
      options?: { untrusted?: boolean },
    ): Promise<void> {
      if (!reference.trim()) throw new Error("There is nothing to send.");
      if (new TextEncoder().encode(reference).length > AGENT_MESSAGE_MAX_BYTES) {
        throw new Error(`The text is longer than the ${AGENT_MESSAGE_MAX_BYTES} bytes that can be sent to an agent.`);
      }
      return enqueue(
        {
          repoPath,
          launcher: "reference",
          reference,
          referenceCheckout: checkout,
          ...(options?.untrusted ? { referenceUntrusted: true as const } : {}),
        },
        signal,
        "The terminal did not take the text in time. Open a terminal session and send it again.",
      );
    },
    /**
     * Types `paths` into the session `requestReference` would choose. The paths
     * go as they are: only the session knows its program and its folder, and so
     * how they are to be quoted.
     */
    async requestPaths(repoPath: string, paths: readonly string[], checkout: string): Promise<void> {
      const named = paths.filter((path) => path.trim());
      if (named.length === 0) throw new Error("There is nothing to send.");
      if (new TextEncoder().encode(named.join(" ")).length > AGENT_MESSAGE_MAX_BYTES) {
        throw new Error("Too many files to send at once.");
      }
      return enqueue(
        { repoPath, launcher: "reference", referencePaths: named, referenceCheckout: checkout },
        undefined,
        "The terminal did not take the files in time. Open a terminal session and drop them again.",
      );
    },
    /** Whether a launch is waiting to be claimed; a caller with its own queue waits for this. */
    get busy(): boolean {
      return busy;
    },
    /**
     * Whether a launch for `repoPath`'s checkout is held at its trust question.
     * It is published synchronously by `request`, so a panel mounted right
     * after the request treats it like a queued launch and opens no tab of
     * its own; a decline or an error clears it.
     */
    awaiting(repoPath: string, options: PathIdentityOptions = { caseInsensitive: isCaseInsensitiveFs() }): boolean {
      return awaitingTrust.some((held) => sameRepo(held, repoPath, options));
    },
    /**
     * Claims the pending launch when it is for `repoPath`'s checkout, by
     * identity — the panel holds its tab's path, the caller whatever path it
     * had, and one checkout spelled two ways is still one.
     */
    take(repoPath: string, options: PathIdentityOptions = { caseInsensitive: isCaseInsensitiveFs() }): LaunchRequest | null {
      if (!pending || !sameRepo(pending.repoPath, repoPath, options)) return null;
      const request = pending;
      pending = null;
      store.set(null);
      return request;
    },
  };
}

export const terminalLaunchRequests = createTerminalLaunchRequests({
  ensureTrusted: (repoPath) => requestRepositoryTrust(repoPath, "Trust Repository", undefined, { offerExtension: false }),
});

/** How a claimed file request is to be opened in the panel that claimed it. */
export interface ClaimedFileOpen {
  mode: "tab" | "split";
  filePath: string;
  line: number | null;
  column: number | null;
  focus: boolean;
  keep: boolean;
  /**
   * The checkout the file is opened in and kept in: the worktree the request
   * names, else the panel's own,
   * spelled "" because `setTabFile` reads an absent checkout as "keep the
   * pane's current one", which would leave a repointed pane in an agent's
   * worktree. A request names a repository, and `take` hands it to the panel
   * whose checkout is that repository, so the file belongs there even when
   * the active tab is an agent hosted in another checkout of it.
   */
  checkout: string;
}

/**
 * The options a panel opens a claimed `requestFile` request with, or null for
 * a request that is no file open. Pure, so the claim path (a Svelte `$effect`
 * vitest does not run) is testable.
 */
export function claimedFileOpen(
  request: Pick<LaunchRequest, "launcher" | "filePath" | "line" | "column" | "fileOpenMode" | "fileFocus" | "fileKeep" | "fileCheckout">,
): ClaimedFileOpen | null {
  if (request.launcher !== "file" || !request.filePath) return null;
  const mode = request.fileOpenMode === "tab" ? "tab" : "split";
  return {
    mode,
    filePath: request.filePath,
    line: request.line ?? null,
    column: request.column ?? null,
    focus: request.fileFocus ?? mode === "tab",
    keep: request.fileKeep === true,
    checkout: request.fileCheckout ?? "",
  };
}

/**
 * The text and checkout of a claimed `requestReference` request, or null for a
 * request that carries none. Pure, so the claim path (a Svelte `$effect`
 * vitest does not run) is testable: the panel must branch on this before it
 * treats any other request as a session to open.
 */
export function claimedReference(
  request: Pick<LaunchRequest, "launcher" | "reference" | "referenceCheckout" | "referenceUntrusted">,
): { text: string; checkout: string; untrusted?: true } | null {
  if (request.launcher !== "reference" || !request.reference) return null;
  return {
    text: request.reference,
    checkout: request.referenceCheckout ?? "",
    ...(request.referenceUntrusted ? { untrusted: true as const } : {}),
  };
}

export const AGENT_KICKOFF_EVENT = "gitpulse-agent-kickoff";
const MAX_QUEUED_KICKOFF = 8;
const KICKOFF_WAIT_MS = 10_000;

export interface AgentKickoffRequest {
  repo: string;
  provider: PromptLauncher;
  prompt: string;
  autoWake: boolean;
  branch?: string;
  worktreePath?: string;
  permissionMode?: PermissionMode;
  /** Agents are held to their caller, so the tab starts in `permissionMode`. */
  holdMode?: boolean;
  /** What the app knows this kickoff by while it limits what agents start. */
  kickoffId?: string;
}

export function parseAgentKickoffRequest(payload: unknown): AgentKickoffRequest | null {
  if (!payload || typeof payload !== "object") return null;
  const raw = payload as Record<string, unknown>;
  if (typeof raw.repo !== "string" || !raw.repo || raw.repo.length > 4096) return null;
  if (!isPromptLauncher(raw.provider)) return null;
  if (typeof raw.prompt !== "string" || !raw.prompt.trim()) return null;
  try {
    agentPromptArgs(raw.provider, raw.prompt);
  } catch {
    return null;
  }
  const branch =
    typeof raw.branch === "string"
      ? raw.branch.trim()
      : undefined;
  if (branch !== undefined && (branch.length > 256 || /[\0\r\n]/.test(branch))) {
    return null;
  }
  const worktreePath =
    typeof raw.worktree_path === "string"
      ? raw.worktree_path.trim()
      : undefined;
  if (worktreePath !== undefined && (worktreePath.length > 4096 || worktreePath.includes("\0"))) {
    return null;
  }
  const permissionMode =
    typeof raw.permission_mode === "string"
      ? PERMISSION_MODES.find((mode) => mode === raw.permission_mode)
      : undefined;
  // Held to a mode this page doesn't know: starting it in another would not hold it.
  if (raw.hold_mode === true && !permissionMode) return null;
  return {
    repo: raw.repo,
    provider: raw.provider,
    prompt: raw.prompt,
    autoWake: raw.auto_wake === true,
    ...(branch ? { branch } : {}),
    ...(worktreePath ? { worktreePath } : {}),
    ...(permissionMode ? { permissionMode } : {}),
    ...(raw.hold_mode === true ? { holdMode: true } : {}),
    ...(typeof raw.kickoff_id === "string" && raw.kickoff_id ? { kickoffId: raw.kickoff_id } : {}),
  };
}

export const AGENT_START_BEYOND_EVENT = "agent-start-beyond-caller";
export const AGENT_START_LIMITED_EVENT = "agent-start-limited";

/**
 * Says when an agent started one that may do more than it can, or than an agent
 * whose permission mode Waylode doesn't know counts as
 * (`agent_start::Beyond`), and when a limit refused a start (`admission::Refusal`).
 */
export async function installAgentStartNotices(): Promise<UnlistenFn> {
  const { toastStore } = await import("../stores/toastStore");
  const stopLimited = await listen(AGENT_START_LIMITED_EVENT, (event) => {
    const reason = (event.payload as { reason?: unknown } | null)?.reason;
    if (typeof reason === "string" && reason) toastStore.warning(`An agent couldn't start another agent. ${reason}`);
  });
  const stopBeyond = await listen(AGENT_START_BEYOND_EVENT, (event) => {
    const start = event.payload as { caller_mode?: unknown; caller_known?: unknown; agent?: unknown; mode?: unknown } | null;
    const label = (value: unknown) => {
      const mode = PERMISSION_MODES.find((known) => known === value);
      return mode && PERMISSION_LABELS[mode].label;
    };
    const from = label(start?.caller_mode);
    const to = label(start?.mode);
    if (!from || !to || !isPromptLauncher(start?.agent)) return;
    if (start.caller_known === false) {
      toastStore.warning(`An agent whose permissions Waylode doesn't know started ${launcherLabel(start.agent)} in ${to}.`);
      return;
    }
    toastStore.warning(`An agent in ${from} started ${launcherLabel(start.agent)} in ${to}, which can do more.`);
  });
  return () => {
    stopLimited();
    stopBeyond();
  };
}

/** Listens for unattended `waylode_kickoff_agent` (`spawn: "terminal"`) requests. */
export async function installAgentKickoffRequests(): Promise<UnlistenFn> {
  const [{ repoStore }, { toastStore }] = await Promise.all([
    import("../stores/repoStore"),
    import("../stores/toastStore"),
  ]);
  const waiting: AgentKickoffRequest[] = [];
  let draining = false;
  const sleep = (ms: number) => new Promise<void>((done) => setTimeout(done, ms));

  async function drain(): Promise<void> {
    if (draining) return;
    draining = true;
    try {
      for (let next = waiting.shift(); next; next = waiting.shift()) {
        try {
          const checkoutPath = next.worktreePath ?? next.repo;
          let canonical: string | null = null;
          const opened = await repoStore.openRepo(checkoutPath, {
            activate: true,
            onReady: (path) => (canonical = path),
          });
          const targetRepo = opened ? (canonical ?? checkoutPath) : null;
          if (!targetRepo) throw new Error(`${checkoutPath} couldn't be opened`);
          repoStore.setTerminalOpen(true);
          for (let waited = 0; terminalLaunchRequests.busy; waited += 100) {
            if (waited >= KICKOFF_WAIT_MS) throw new Error(TERMINAL_SESSION_PENDING);
            await sleep(100);
          }
          await terminalLaunchRequests.request(targetRepo, next.provider, next.prompt, undefined, {
            autoWake: next.autoWake,
            ...(next.branch ? { name: next.branch } : {}),
            ...(next.permissionMode ? { permissionMode: next.permissionMode } : {}),
            ...(next.holdMode ? { holdMode: true } : {}),
            ...(next.kickoffId ? { kickoffId: next.kickoffId } : {}),
          });
        } catch (cause) {
          toastStore.error(`An agent kickoff session did not open: ${formatError(cause)}`);
        }
      }
    } finally {
      draining = false;
    }
  }

  return listen(AGENT_KICKOFF_EVENT, (event) => {
    const request = parseAgentKickoffRequest(event.payload);
    if (!request) return;
    if (waiting.length >= MAX_QUEUED_KICKOFF) {
      toastStore.error(
        `An agent kickoff session was not opened: ${MAX_QUEUED_KICKOFF} requests are already waiting.`,
      );
      return;
    }
    waiting.push(request);
    void drain();
  });
}
