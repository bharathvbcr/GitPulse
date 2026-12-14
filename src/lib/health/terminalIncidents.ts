import { writable, type Readable } from "svelte/store";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { INCIDENT_EVENT, parseIncident, type TerminalIncident } from "../terminal/incident";

export interface TerminalIncidentsState {
  incidents: TerminalIncident[];
  loaded: boolean;
  readError: string | null;
  watchError: string | null;
}

const INITIAL_TERMINAL_INCIDENTS_STATE: TerminalIncidentsState = {
  incidents: [],
  loaded: false,
  readError: null,
  watchError: null,
};

const terminalIncidentsWritable = writable<TerminalIncidentsState>({
  ...INITIAL_TERMINAL_INCIDENTS_STATE,
});

/** Live terminal-incident state published by TerminalIncidentsSection for Health summary facets. */
export const terminalIncidentsState: Readable<TerminalIncidentsState> = {
  subscribe: terminalIncidentsWritable.subscribe,
};

export function setTerminalIncidentsState(next: TerminalIncidentsState): void {
  terminalIncidentsWritable.set(next);
}

export function resetTerminalIncidentsStateForTests(): void {
  terminalIncidentsWritable.set({ ...INITIAL_TERMINAL_INCIDENTS_STATE });
}

export {
  describeEndState,
  dismissSessionLedgerRow,
  reopenAllSessionLedgerOffers,
  reopenBannerHeading,
  reopenSessionLedgerOffer,
  reopenableOffers,
  LEDGER_UNRECONCILED_TEXT,
  offerRows,
  topLevelOffers,
  sessionLedgerStore,
  subscribeSessionLedger,
  type SessionLedgerOffer,
} from "../terminal/sessionLedger";

/** The backend keeps this many; the view never holds more. */
export const MAX_INCIDENTS_SHOWN = 32;

/**
 * Folds one incident into the list: newest first, one row per id (a re-read
 * and the live event can both carry the same incident), bounded.
 */
export function mergeIncident(
  list: readonly TerminalIncident[],
  incoming: TerminalIncident,
): TerminalIncident[] {
  const rest = list.filter((incident) => incident.id !== incoming.id);
  return [incoming, ...rest]
    .sort((a, b) => b.at_ms - a.at_ms)
    .slice(0, MAX_INCIDENTS_SHOWN);
}

/** "pkill[89829]", or the stated reason there is no sender. */
export function describeSender(incident: TerminalIncident): string {
  return incident.sender
    ? `${incident.sender.name}[${incident.sender.pid}]`
    : `unknown (${incident.sender_note})`;
}

/** Recorded incidents; a row that is not one is dropped, not trusted. */
export async function loadTerminalIncidents(): Promise<TerminalIncident[]> {
  const rows = await invoke<unknown[]>("cmd_terminal_incidents");
  return rows.map(parseIncident).filter((row): row is TerminalIncident => row !== null);
}

/** Subscribes to live incidents; resolves to the unlisten function. */
export async function watchTerminalIncidents(
  onIncident: (incident: TerminalIncident) => void,
): Promise<() => void> {
  if (!isTauri()) return () => {};
  return listen<unknown>(INCIDENT_EVENT, (event) => {
    const incident = parseIncident(event.payload);
    if (incident) onIncident(incident);
  });
}
