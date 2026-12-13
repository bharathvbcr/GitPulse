import { listen } from "@tauri-apps/api/event";
import { writable, type Readable } from "svelte/store";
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
} from "../terminal/sessionLedger";

/** The backend keeps this many; the view never holds more. */
export const MAX_INCIDENTS_SHOWN = 32;

/**
 * Shared reactive state for terminal incidents so both `TerminalIncidentsSection`
 * and `HealthPanel` (Copy report / Fix with Manvi) read the exact same list and
 * load errors without prop drilling or duplicate IPC calls.
 */
export interface TerminalIncidentsState {
  incidents: TerminalIncident[];
  loadError: string | null;
  loaded: boolean;
}

const EMPTY_INCIDENTS_STATE: TerminalIncidentsState = {
  incidents: [],
  loadError: null,
  loaded: false,
};

const incidentsStore = writable<TerminalIncidentsState>(EMPTY_INCIDENTS_STATE);

export const terminalIncidentsStore: Readable<TerminalIncidentsState> = {
  subscribe: incidentsStore.subscribe,
};

function failureLine(verb: string, object: string, cause: unknown): string {
  const failure = describeFailure({ verb, object }, cause);
  return failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
}

let subscriberCount = 0;
let eventStop: (() => void) | null = null;
let listenEpoch = 0;

/**
 * Reference-counted subscription keeping `terminalIncidentsStore` in sync with
 * recorded and live terminal incidents. Live events that arrive while the
 * initial read is in flight are merged rather than overwritten.
 */
export function subscribeTerminalIncidents(): () => void {
  subscriberCount += 1;
  if (subscriberCount === 1) {
    const epoch = ++listenEpoch;
    void watchTerminalIncidents((incident) => {
      if (epoch !== listenEpoch || subscriberCount === 0) return;
      incidentsStore.update((current) => ({
        ...current,
        incidents: mergeIncident(current.incidents, incident),
      }));
    })
      .then((stop) => {
        if (epoch !== listenEpoch || subscriberCount === 0) {
          stop();
          return;
        }
        eventStop = stop;
      })
      .catch((cause) => {
        if (epoch !== listenEpoch || subscriberCount === 0) return;
        incidentsStore.update((current) => ({
          ...current,
          loadError: failureLine("watch", "terminal incidents", cause),
        }));
      });
    void loadTerminalIncidents()
      .then((rows) => {
        if (epoch !== listenEpoch || subscriberCount === 0) return;
        incidentsStore.update((current) => ({
          ...current,
          incidents: rows.reduce((merged, row) => mergeIncident(merged, row), current.incidents),
        }));
      })
      .catch((cause) => {
        if (epoch !== listenEpoch || subscriberCount === 0) return;
        incidentsStore.update((current) => ({
          ...current,
          loadError: failureLine("read", "terminal incidents", cause),
        }));
      })
      .finally(() => {
        if (epoch !== listenEpoch || subscriberCount === 0) return;
        incidentsStore.update((current) => ({
          ...current,
          loaded: true,
        }));
      });
  }
  let active = true;
  return () => {
    if (!active) return;
    active = false;
    subscriberCount = Math.max(0, subscriberCount - 1);
    if (subscriberCount === 0) {
      listenEpoch += 1;
      eventStop?.();
      eventStop = null;
    }
  };
}

/** Replaces the reactive terminal-incidents snapshot in unit tests. */
export function setTerminalIncidentsStateForTest(
  state: Partial<TerminalIncidentsState>,
): void {
  incidentsStore.set({
    incidents: state.incidents ? [...state.incidents] : [],
    loadError: state.loadError ?? null,
    loaded: state.loaded ?? true,
  });
}

/** Resets shared terminal-incidents state and subscription counters in unit tests. */
export function resetTerminalIncidentsForTest(): void {
  subscriberCount = 0;
  listenEpoch += 1;
  eventStop?.();
  eventStop = null;
  incidentsStore.set(EMPTY_INCIDENTS_STATE);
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
