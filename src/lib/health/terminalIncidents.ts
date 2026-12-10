import { listen } from "@tauri-apps/api/event";
import { get, writable, type Readable } from "svelte/store";
import { createListenerTracker } from "../dom/listenerTracker";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { INCIDENT_EVENT, parseIncident, type TerminalIncident } from "../terminal/incident";
import {
  dismissSessionLedgerRow,
  reopenAllSessionLedgerOffers,
  reopenSessionLedgerOffer,
  sessionLedgerStore,
  subscribeSessionLedger,
  type ReopenOfferResult,
  type SessionLedgerOffer,
} from "../terminal/sessionLedger";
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
  type ReopenOfferResult,
  type SessionLedgerOffer,
} from "../terminal/sessionLedger";

/** The backend keeps this many; the view never holds more. */
export const MAX_INCIDENTS_SHOWN = 32;

/** Shared reactive state for terminal incidents and ledger recovery actions. */
export interface TerminalIncidentsState {
  incidents: TerminalIncident[];
  loaded: boolean;
  loadError: string | null;
  reopeningRowId: string | null;
  reopeningAll: boolean;
  reopenAllError: string | null;
  ledgerRowErrors: Record<string, string>;
}

const INITIAL_TERMINAL_INCIDENTS_STATE: TerminalIncidentsState = {
  incidents: [],
  loaded: false,
  loadError: null,
  reopeningRowId: null,
  reopeningAll: false,
  reopenAllError: null,
  ledgerRowErrors: {},
};

const incidentsState = writable<TerminalIncidentsState>({ ...INITIAL_TERMINAL_INCIDENTS_STATE });

export const terminalIncidentsStore: Readable<TerminalIncidentsState> = {
  subscribe: incidentsState.subscribe,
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

let subscriberCount = 0;
let activeListeners: ReturnType<typeof createListenerTracker> | null = null;
let subscriptionEpoch = 0;

/** Refreshes recorded terminal incidents into the shared store. */
export async function refreshTerminalIncidents(): Promise<TerminalIncident[]> {
  if (!isTauri()) {
    incidentsState.update((current) => ({ ...current, loaded: true }));
    return get(incidentsState).incidents;
  }
  try {
    const rows = await loadTerminalIncidents();
    let merged: TerminalIncident[] = [];
    incidentsState.update((current) => {
      merged = rows.reduce((acc, row) => mergeIncident(acc, row), current.incidents);
      return { ...current, incidents: merged, loadError: null, loaded: true };
    });
    return merged;
  } catch (cause) {
    const message = failureLine("read", "terminal incidents", cause);
    incidentsState.update((current) => ({ ...current, loadError: message, loaded: true }));
    return get(incidentsState).incidents;
  }
}

/**
 * Keeps `terminalIncidentsStore` and `sessionLedgerStore` synchronized while
 * any Health surface is mounted. Ref-counted so multiple surfaces share one
 * backend subscription and one initial read.
 */
export function subscribeTerminalIncidents(): () => void {
  subscriberCount += 1;
  if (subscriberCount === 1) {
    const epoch = ++subscriptionEpoch;
    const listeners = createListenerTracker();
    activeListeners = listeners;
    listeners.track(subscribeSessionLedger());
    if (!isTauri()) {
      incidentsState.update((current) => ({ ...current, loaded: true }));
    } else {
      // Live events that arrive while the first read is in flight must survive it.
      void watchTerminalIncidents((incident) => {
        if (epoch !== subscriptionEpoch) return;
        incidentsState.update((current) => ({
          ...current,
          incidents: mergeIncident(current.incidents, incident),
        }));
      })
        .then((stop) => {
          if (epoch !== subscriptionEpoch) {
            stop();
            return;
          }
          listeners.track(stop);
        })
        .catch((cause) => {
          if (epoch !== subscriptionEpoch) return;
          incidentsState.update((current) => ({
            ...current,
            loadError: failureLine("watch", "terminal incidents", cause),
          }));
        });
      void loadTerminalIncidents()
        .then((rows) => {
          if (epoch !== subscriptionEpoch) return;
          incidentsState.update((current) => ({
            ...current,
            incidents: rows.reduce((merged, row) => mergeIncident(merged, row), current.incidents),
            loadError: null,
            loaded: true,
          }));
        })
        .catch((cause) => {
          if (epoch !== subscriptionEpoch) return;
          incidentsState.update((current) => ({
            ...current,
            loadError: failureLine("read", "terminal incidents", cause),
            loaded: true,
          }));
        });
    }
  }
  let active = true;
  return () => {
    if (!active) return;
    active = false;
    subscriberCount = Math.max(0, subscriberCount - 1);
    if (subscriberCount === 0) {
      subscriptionEpoch += 1;
      activeListeners?.dispose();
      activeListeners = null;
    }
  };
}

/** Reopens one ledger offer and updates shared in-flight and per-row error state. */
export async function reopenTerminalLedgerOffer(offer: SessionLedgerOffer): Promise<ReopenOfferResult> {
  incidentsState.update((current) => ({ ...current, reopeningRowId: offer.row_id }));
  try {
    const outcome = await reopenSessionLedgerOffer(offer);
    incidentsState.update((current) => {
      const nextErrors = { ...current.ledgerRowErrors };
      if (!outcome.reopened) {
        nextErrors[offer.row_id] = outcome.error;
      } else {
        delete nextErrors[offer.row_id];
      }
      return { ...current, ledgerRowErrors: nextErrors };
    });
    return outcome;
  } finally {
    incidentsState.update((current) =>
      current.reopeningRowId === offer.row_id ? { ...current, reopeningRowId: null } : current,
    );
  }
}

/**
 * Reopens all currently resumable top-level ledger offers through one shared
 * in-flight flag so the escalation banner and bottom section stay in sync.
 */
export async function reopenAllTerminalLedgerOffers(
  offers?: readonly SessionLedgerOffer[],
): Promise<{ reopened: number; failed: number; skipped: number; results: ReopenOfferResult[] }> {
  if (get(incidentsState).reopeningAll) {
    return { reopened: 0, failed: 0, skipped: 0, results: [] };
  }
  incidentsState.update((current) => ({ ...current, reopeningAll: true, reopenAllError: null }));
  try {
    const source = offers ?? get(sessionLedgerStore).offers;
    const summary = await reopenAllSessionLedgerOffers(source);
    incidentsState.update((current) => {
      const nextErrors = { ...current.ledgerRowErrors };
      let firstError: string | null = null;
      for (const item of summary.results) {
        if (!item.reopened) {
          nextErrors[item.offer.row_id] = item.error;
          if (!firstError) firstError = item.error;
        } else {
          delete nextErrors[item.offer.row_id];
        }
      }
      const reopenAllError =
        summary.failed === 0
          ? null
          : summary.failed === 1
            ? firstError ?? "Couldn't reopen 1 session."
            : `Couldn't reopen ${summary.failed} sessions${firstError ? `: ${firstError}` : "."}`;
      return { ...current, ledgerRowErrors: nextErrors, reopenAllError };
    });
    return summary;
  } catch (cause) {
    const message = failureLine("reopen", "interrupted sessions", cause);
    incidentsState.update((current) => ({ ...current, reopenAllError: message }));
    return { reopened: 0, failed: 1, skipped: 0, results: [] };
  } finally {
    incidentsState.update((current) => ({ ...current, reopeningAll: false }));
  }
}

/** Dismisses one session ledger row and clears/records its shared error state. */
export async function dismissTerminalLedgerRow(rowId: string): Promise<void> {
  incidentsState.update((current) => {
    if (!(rowId in current.ledgerRowErrors)) return current;
    const nextErrors = { ...current.ledgerRowErrors };
    delete nextErrors[rowId];
    return { ...current, ledgerRowErrors: nextErrors };
  });
  try {
    await dismissSessionLedgerRow(rowId);
  } catch (cause) {
    const message = failureLine("dismiss", "session offer", cause);
    incidentsState.update((current) => ({
      ...current,
      ledgerRowErrors: { ...current.ledgerRowErrors, [rowId]: message },
    }));
  }
}

/** Test-only helper to seed terminal incidents store state. */
export function setTerminalIncidentsForTest(next: Partial<TerminalIncidentsState>): void {
  incidentsState.update((current) => ({ ...current, ...next }));
}

/** Test-only helper to reset terminal incidents store state. */
export function resetTerminalIncidentsForTests(): void {
  incidentsState.set({ ...INITIAL_TERMINAL_INCIDENTS_STATE, ledgerRowErrors: {} });
}
