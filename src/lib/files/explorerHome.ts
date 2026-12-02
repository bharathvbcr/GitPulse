import { writable, type Readable } from "svelte/store";

/**
 * Where the one docked Explorer lives: the app sidebar's Explorer view or the
 * terminal's explorer column (its Files section, or the column beside the
 * panes).
 *
 * The two docks show the same tree, so showing both is a duplicate. Opening
 * the Explorer in one place claims it, and the other place gives it up: the
 * sidebar falls back to its Git view, the terminal closes its column and
 * leaves the Files section for Shell. A claim is made only by a reader's own
 * move (`sidebarNavStore.setView("files")`, `terminalExplorerSidebar.setOpen`
 * or `.toggle` opening it, entering the Files section), so the two hosts
 * never answer each other back and forth.
 *
 * `null` means no one has claimed it since launch. Both places can then be
 * open from their saved settings, and the terminal hides its column while the
 * sidebar shows the Explorer (`dockedExplorerVisible`).
 */
export type ExplorerHome = "sidebar" | "terminal";

const home = writable<ExplorerHome | null>(null);

export const explorerHome: Readable<ExplorerHome | null> = { subscribe: home.subscribe };

/** The reader opened the Explorer at `place`; the other place gives it up. */
export function claimExplorer(place: ExplorerHome): void {
  home.set(place);
}

/**
 * Whether the terminal's explorer column is on screen: wanted there, and not
 * already showing in the sidebar unless the terminal holds the claim.
 */
export function dockedExplorerVisible(input: {
  readonly wanted: boolean;
  readonly sidebarShowsExplorer: boolean;
  readonly home: ExplorerHome | null;
}): boolean {
  if (!input.wanted) return false;
  return !input.sidebarShowsExplorer || input.home === "terminal";
}
