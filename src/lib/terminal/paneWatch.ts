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
import { replacePaneInGroups, type SplitGroup } from "./splitTree";
import { createTab, type TabState } from "./tabs";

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
  /** Null while the panel is not laid out: nothing can be said of its panes then. */
  facts(id: string): PaneFacts | null;
  /** Told once per tab. */
  onFault(id: string, fault: PaneFault, facts: PaneFacts): void;
}

export interface PaneWatch {
  /** What is on show may have changed: each tab new to it is judged once it has had time to appear. */
  look(): void;
  stop(): void;
}

export function createPaneWatch(options: PaneWatchOptions): PaneWatch {
  /** One clock per tab: looking again while a tab's clock runs never starts it over. */
  const clocks = new Map<string, ReturnType<typeof setTimeout>>();
  const told = new Set<string>();

  function read(id: string): { fault: PaneFault; facts: PaneFacts } | null {
    if (!options.shown().includes(id)) return null;
    const facts = options.facts(id);
    const fault = facts && paneFault(facts);
    return facts && fault ? { fault, facts } : null;
  }

  function arm(id: string, run: () => void, ms: number) {
    clocks.set(id, setTimeout(() => { clocks.delete(id); run(); }, ms));
  }

  function forget(id: string) {
    clearTimeout(clocks.get(id));
    clocks.delete(id);
  }

  return {
    look() {
      const shown = options.shown();
      for (const id of [...clocks.keys()]) if (!shown.includes(id)) forget(id);
      for (const id of shown) {
        if (told.has(id) || clocks.has(id)) continue;
        arm(id, () => {
          const first = read(id);
          if (!first) return;
          arm(id, () => {
            const again = read(id);
            if (again?.fault !== first.fault) return;
            told.add(id);
            options.onFault(id, again.fault, again.facts);
          }, PANE_RECHECK_MS);
        }, PANE_NOTICE_MS);
      }
    },
    stop() {
      for (const id of [...clocks.keys()]) forget(id);
    },
  };
}

/**
 * The strip and the splits with the shell `id`, whose pane never opened,
 * replaced by a fresh tab at the same position and in the same split pane. It
 * keeps all the person and the launch gave the tab (name, pin, checkout, start
 * folder); only what a program said goes. Null when there is no such tab.
 */
export function reopenShellTab(
  state: TabState,
  groups: readonly SplitGroup[],
  id: string,
): { state: TabState; groups: SplitGroup[]; id: string } | null {
  const tab = state.tabs.find((candidate) => candidate.id === id);
  if (!tab) return null;
  const fresh = { ...tab, ...createTab("shell") };
  return {
    state: {
      tabs: state.tabs.map((candidate) => (candidate.id === id ? fresh : candidate)),
      activeId: state.activeId === id ? fresh.id : state.activeId,
    },
    groups: replacePaneInGroups(groups, id, fresh.id),
    id: fresh.id,
  };
}
