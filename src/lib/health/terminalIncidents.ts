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

export interface TerminalIncidentsState {
  incidents: TerminalIncident[];
  loadError: string | null;
  loaded: boolean;
}

const INITIAL_INCIDENTS_STATE: TerminalIncidentsState = {
  incidents: [],
  loadError: null,
  loaded: false,
};

function incidentFailureLine(verb: string, object: string, cause: unknown): string {
  const failure = describeFailure({ verb, object }, cause);
  return failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
}

const incidentsState = writable<TerminalIncidentsState>(INITIAL_INCIDENTS_STATE);
let incidentsSubscriberCount = 0;
let incidentsEpoch = 0;
let incidentsUnlisten: (() => void) | null = null;

function startTerminalIncidentsFeed(): void {
  if (!isTauri()) return;
  const epoch = ++incidentsEpoch;
  // Live events that arrive while the first read is in flight must survive it.
  void watchTerminalIncidents((incident) => {
    if (epoch !== incidentsEpoch) return;
    incidentsState.update((current) => ({
      ...current,
      incidents: mergeIncident(current.incidents, incident),
    }));
  })
    .then((stop) => {
      if (epoch !== incidentsEpoch || incidentsSubscriberCount === 0) {
        stop();
        return;
      }
      incidentsUnlisten = stop;
    })
    .catch((cause) => {
      if (epoch !== incidentsEpoch) return;
      incidentsState.update((current) => ({
        ...current,
        loadError: incidentFailureLine("watch", "terminal incidents", cause),
      }));
    });

  loadTerminalIncidents()
    .then((rows) => {
      if (epoch !== incidentsEpoch) return;
      incidentsState.update((current) => ({
        ...current,
        incidents: rows.reduce((merged, row) => mergeIncident(merged, row), current.incidents),
        loadError: null,
        loaded: true,
      }));
    })
    .catch((cause) => {
      if (epoch !== incidentsEpoch) return;
      incidentsState.update((current) => ({
        ...current,
        loadError: incidentFailureLine("read", "terminal incidents", cause),
        loaded: true,
      }));
    });
}

/**
 * Shared terminal incidents store kept live while subscribed (by HealthPanel
 * and TerminalIncidentsSection) so the verdict and section never disagree.
 */
export const terminalIncidentsStore: Readable<TerminalIncidentsState> = {
  subscribe(run, invalidate) {
    incidentsSubscriberCount += 1;
    if (incidentsSubscriberCount === 1) {
      startTerminalIncidentsFeed();
    }
    const unsub = incidentsState.subscribe(run, invalidate);
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      unsub();
      incidentsSubscriberCount = Math.max(0, incidentsSubscriberCount - 1);
      if (incidentsSubscriberCount === 0) {
        incidentsEpoch += 1;
        incidentsUnlisten?.();
        incidentsUnlisten = null;
      }
    };
  },
};

/** Test-only seam to seed terminal incident state in unit/SSR tests. */
export function setTerminalIncidentsForTest(next: TerminalIncidentsState): void {
  incidentsState.set(next);
}

/** Test-only seam to reset terminal incident store state between tests. */
export function resetTerminalIncidentsForTests(): void {
  incidentsEpoch += 1;
  incidentsUnlisten?.();
  incidentsUnlisten = null;
  incidentsState.set(INITIAL_INCIDENTS_STATE);
}
