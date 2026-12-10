import { listen } from "@tauri-apps/api/event";
import { writable, type Readable } from "svelte/store";
import { createListenerTracker } from "../dom/listenerTracker";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { INCIDENT_EVENT, parseIncident, type TerminalIncident } from "../terminal/incident";
import { describeFailure } from "../ui/copy/describeFailure";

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
  type SessionLedgerStoreState,
} from "../terminal/sessionLedger";

/** The backend keeps this many; the view never holds more. */
export const MAX_INCIDENTS_SHOWN = 32;

export interface TerminalIncidentsState {
  incidents: TerminalIncident[];
  loaded: boolean;
  error: string | null;
}

const EMPTY_INCIDENTS_STATE: TerminalIncidentsState = {
  incidents: [],
  loaded: false,
  error: null,
};

function failureLine(verb: string, object: string, cause: unknown): string {
  const failure = describeFailure({ verb, object }, cause);
  return failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
}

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

/**
 * Shared terminal-incident state so HealthPanel and TerminalIncidentsSection
 * share one IPC load and one live event subscription without duplicate calls.
 */
const incidentsWritable = writable<TerminalIncidentsState>(EMPTY_INCIDENTS_STATE, () => {
  if (!isTauri()) return () => {};
  let active = true;
  const listeners = createListenerTracker();
  // Live events that arrive while the first read is in flight must survive it.
  void watchTerminalIncidents((incident) => {
    if (!active) return;
    incidentsWritable.update((current) => ({
      ...current,
      incidents: mergeIncident(current.incidents, incident),
    }));
  })
    .then((stop) => listeners.track(stop))
    .catch((cause) => {
      if (!active) return;
      incidentsWritable.update((current) => ({
        ...current,
        error: failureLine("watch", "terminal incidents", cause),
      }));
    });
  void loadTerminalIncidents()
    .then((rows) => {
      if (!active) return;
      incidentsWritable.update((current) => ({
        incidents: rows.reduce((merged, row) => mergeIncident(merged, row), current.incidents),
        loaded: true,
        error: null,
      }));
    })
    .catch((cause) => {
      if (!active) return;
      incidentsWritable.update((current) => ({
        ...current,
        loaded: true,
        error: failureLine("read", "terminal incidents", cause),
      }));
    });
  return () => {
    active = false;
    listeners.dispose();
  };
});

export const terminalIncidentsStore: Readable<TerminalIncidentsState> = {
  subscribe: incidentsWritable.subscribe,
};

/** Test-only helper to seed terminal incident state in unit/SSR tests. */
export function setTerminalIncidentsForTest(next: TerminalIncidentsState): void {
  incidentsWritable.set({
    incidents: [...next.incidents],
    loaded: next.loaded,
    error: next.error,
  });
}

/** Test-only helper to reset terminal incident state between tests. */
export function resetTerminalIncidentsForTests(): void {
  incidentsWritable.set(EMPTY_INCIDENTS_STATE);
}
