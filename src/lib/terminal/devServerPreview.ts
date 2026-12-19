// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a terminal's **Preview** chip offers, and when it stops offering it.
 *
 * The chip names a page this terminal is serving, so it is shown only for a
 * port the session's own processes are listening on (the port radar,
 * `cmd_terminal_listening_ports`, which already leaves out the agent CLIs'
 * own plumbing). A loopback URL in the output is only a hint: it says which
 * listening port to prefer and keeps the path the server printed, but it is
 * never shown on its own. An agent quoting `localhost:5173`, a log line, a
 * replayed transcript and a server that has since stopped all print one, and
 * each used to put up a chip that opened an empty page.
 *
 * A hint is checked at once, so a chip follows the line that announced the
 * server rather than the radar's backoff. A shown chip is checked again at
 * once when a command finishes (how a server stopped with Ctrl-C ends), and
 * otherwise on a slow `RECHECK_MS` cadence, skipped while the chip is
 * dismissed, since each check is a process-table scan. It comes down after `MISSES_TO_CLEAR` answers in a row that lack
 * its port: one miss can be a process the radar's candidate cap skipped. The
 * answer asked for when a command ended is decisive on its own: the process
 * that held the port has just gone, so one miss takes the chip down. Only
 * an answer counts; a check that failed is not reported here, so it changes
 * nothing. A server outside the terminal's process tree (a container, a tmux
 * server) is not this terminal's, and gets no chip.
 */

/** How often a shown, undismissed chip is checked again while its pane is on screen. */
export const RECHECK_MS = 15_000;
/** Answers in a row without the chip's port that take it down. */
export const MISSES_TO_CLEAR = 2;

export interface DevServerPreview {
  /** Output named a loopback URL. Remembered as the preferred page; never shown alone. */
  hint(url: string): void;
  /**
   * A listening-ports answer for the session. Returns the URL the chip shows
   * now. `commandEnded`: asked because a command just finished, so a missing
   * port clears the chip at once.
   */
  answer(ports: readonly number[], options?: { commandEnded?: boolean }): string | null;
  /** The URL the chip shows, or null for no chip. */
  readonly url: string | null;
  /** Back to a session that has shown nothing (the stream restarted or the session ended). */
  reset(): void;
}

interface Candidate {
  url: string;
  port: number;
}

function validPort(port: number): boolean {
  return Number.isInteger(port) && port > 0 && port <= 65_535;
}

/** The TCP port `url` connects to, or null when it names none. */
export function urlPort(url: string): number | null {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  const port = parsed.port ? Number(parsed.port) : parsed.protocol === "https:" ? 443 : parsed.protocol === "http:" ? 80 : NaN;
  return validPort(port) ? port : null;
}

export function createDevServerPreview(): DevServerPreview {
  let hinted: Candidate | null = null;
  let shown: Candidate | null = null;
  let misses = 0;

  return {
    hint(url) {
      const port = urlPort(url);
      if (port !== null) hinted = { url, port };
    },
    answer(ports, options = {}) {
      const open = ports.filter(validPort);
      if (shown) {
        if (open.includes(shown.port)) {
          misses = 0;
          return shown.url;
        }
        misses += 1;
        if (misses < MISSES_TO_CLEAR && !options.commandEnded) return shown.url;
        shown = null;
        misses = 0;
      }
      if (hinted && open.includes(hinted.port)) {
        shown = hinted;
      } else if (open.length > 0) {
        shown = { url: `http://localhost:${open[0]}`, port: open[0] };
      }
      return shown?.url ?? null;
    },
    get url() {
      return shown?.url ?? null;
    },
    reset() {
      hinted = null;
      shown = null;
      misses = 0;
    },
  };
}
