// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Notices a terminal tab that is on show and has no pane to show for it.
 *
 * `startNotice.ts` speaks from inside a mounted session. A tab whose session
 * never mounted has nobody to speak for it: seen live, a split drew the tab and
 * left its half of the dock empty, with no title bar, no process and no error.
 * So the panel asks for itself, from what is really in the document, not from
 * the state that was meant to put it there.
 */

/** How long a tab may be on show before a pane it still lacks is called missing. */
export const PANE_NOTICE_MS = 3_000;
/** A second look before saying so: after a frozen page the timer can run ahead of the mount it waits for. */
export const PANE_RECHECK_MS = 750;

export interface PaneFacts {
  /** The tab's pane element is in the document. */
  inDocument: boolean;
  /** That element is laid out with a size. */
  hasBox: boolean;
  /** The tab's session component is mounted. */
  mounted: boolean;
}

/** `unopened`: no session was ever mounted. `hidden`: one is, in a pane nobody can see. */
export type PaneFault = "unopened" | "hidden";

export function paneFault(facts: PaneFacts): PaneFault | null {
  if (!facts.mounted) return "unopened";
  return facts.inDocument && facts.hasBox ? null : "hidden";
}

/** `retry`: the notice offers to open the tab again. `retried`: this tab is itself that second try. */
export function paneFaultText(fault: PaneFault, label: string, options: { retry: boolean; retried: boolean }): string {
  if (fault === "hidden") return `${label} is open, but Waylode isn't showing it. Select another tab, then this one.`;
  if (options.retried) return `${label} didn't open this time either. Restart Waylode to open terminals here again.`;
  return options.retry
    ? `${label} didn't open. Nothing is running in it.`
    : `${label} didn't open. Close its tab and open it again.`;
}

export interface PaneWatchOptions {
  /** The terminal tabs that should be on screen now; empty while the panel itself is not. */
  shown(): readonly string[];
  facts(id: string): PaneFacts;
  /** Told once per tab. */
  onFault(id: string, fault: PaneFault, facts: PaneFacts): void;
}

export interface PaneWatch {
  /** What is on show changed: look at it once it has had time to appear. */
  look(): void;
  stop(): void;
}

export function createPaneWatch(options: PaneWatchOptions): PaneWatch {
  let timer: ReturnType<typeof setTimeout> | null = null;
  const told = new Set<string>();

  function faults(): Map<string, { fault: PaneFault; facts: PaneFacts }> {
    const found = new Map<string, { fault: PaneFault; facts: PaneFacts }>();
    for (const id of options.shown()) {
      if (told.has(id)) continue;
      const facts = options.facts(id);
      const fault = paneFault(facts);
      if (fault) found.set(id, { fault, facts });
    }
    return found;
  }

  function stop() {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  }

  function arm(run: () => void, ms: number) {
    stop();
    timer = setTimeout(() => { timer = null; run(); }, ms);
  }

  return {
    look() {
      arm(() => {
        const first = faults();
        if (first.size === 0) return;
        arm(() => {
          for (const [id, { fault, facts }] of faults()) {
            if (first.get(id)?.fault !== fault) continue;
            told.add(id);
            options.onFault(id, fault, facts);
          }
        }, PANE_RECHECK_MS);
      }, PANE_NOTICE_MS);
    },
    stop,
  };
}
