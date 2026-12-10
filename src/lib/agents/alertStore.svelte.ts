/**
 * Reactive unified agent alert store combining:
 * - `$headerAgentPlane`
 * - `$terminalSessions`
 * - `$sessionActivity` (structural updates only, ignoring 1 Hz output ticks)
 * - live `maviStore` records
 *
 * Consumed by `RepoTabBar`, `TerminalPill`, `TerminalPillMenu`, and
 * `TerminalPanel` / `DockHeader`.
 */

import { fromStore, readable, type Readable } from "svelte/store";
import { repoStore } from "../stores/repoStore";
import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
import { maviStore } from "../mavi/store.svelte";
import { sessionActivity, type SessionActivity } from "../terminal/sessionActivity";
import { terminalSessions } from "../terminal/sessionRegistry";
import { headerAgentPlane } from "./headerPlane";
import {
  deriveAgentAlerts,
  type AgentAlert,
  type AgentAlertSeverity,
  type AgentAlertSnapshot,
  type MaviAlertRecord,
  type RepoAlertSummary,
} from "./alerts";

const structuralSessionActivity: Readable<ReadonlyMap<string, SessionActivity>> = readable<
  ReadonlyMap<string, SessionActivity>
>(
  new Map<string, SessionActivity>(),
  (set) => sessionActivity.subscribeStructural((value) => set(value)),
);

class AgentAlertStore {
  private readonly planeRef = fromStore(headerAgentPlane);
  private readonly sessionsRef = fromStore(terminalSessions);
  private readonly activityRef = fromStore(structuralSessionActivity);
  private readonly repoRef = fromStore(repoStore);

  private readonly derivedSnapshot = $derived.by<AgentAlertSnapshot>(() => {
    const paths = { caseInsensitive: isCaseInsensitiveFs() };
    const maviRecords: MaviAlertRecord[] = maviStore.records.map((record) => ({
      record,
      status: maviStore.status(record),
      summary: maviStore.summaryOf(record),
    }));
    return deriveAgentAlerts({
      plane: this.planeRef.current.plane,
      sessions: this.sessionsRef.current,
      activity: this.activityRef.current,
      mavi: maviRecords,
      checkouts: this.repoRef.current.openTabs ?? [],
      paths,
    });
  });

  get snapshot(): AgentAlertSnapshot {
    return this.derivedSnapshot;
  }

  get alerts(): readonly AgentAlert[] {
    return this.derivedSnapshot.alerts;
  }

  get total(): number {
    return this.derivedSnapshot.total;
  }

  get failedCount(): number {
    return this.derivedSnapshot.failedCount;
  }

  get waitingCount(): number {
    return this.derivedSnapshot.waitingCount;
  }

  get highestSeverity(): AgentAlertSeverity | null {
    return this.derivedSnapshot.highestSeverity;
  }

  get byRepo(): ReadonlyMap<string, RepoAlertSummary> {
    return this.derivedSnapshot.byRepo;
  }

  forRepo(repoPath: string): RepoAlertSummary | null {
    if (!repoPath) return null;
    const key = identityKey(repoPath, { caseInsensitive: isCaseInsensitiveFs() });
    if (!key) return null;
    return this.derivedSnapshot.byRepo.get(key) ?? null;
  }
}

export const agentAlertStore = new AgentAlertStore();
