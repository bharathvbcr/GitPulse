/**
 * The Agents plane as the header reads it: one projection shared by the view
 * bar's Agents pill and every repository tab's attention mark.
 *
 * It is the plane the Agents surface projects (`projectAgentPlane`) over the
 * same stores, minus task attempts (`tasks: null`: the header does not watch
 * the board). A projection per tab, or per pill, would redo the same tree
 * walk, and `sessionActivity` publishes as often as once a second per session,
 * so the store re-emits only when what the plane reads has changed.
 */

import { readable, type Readable } from "svelte/store";
import { isCaseInsensitiveFs } from "../repos/paths";
import { sessionActivity, type SessionActivity } from "../terminal/sessionActivity";
import { terminalSessions } from "../terminal/sessionRegistry";
import { agentDirectories } from "./cwd";
import { planeTerminals } from "./repoAttention";
import type { AgentPlane, PlaneProbe } from "./plane";
import { agentPlaneStore } from "./store";

export interface HeaderPlane {
  plane: AgentPlane;
  /** What the last sweep read, for telling "no agents" from "never read". */
  probes: readonly PlaneProbe[];
}

const paths = () => ({ caseInsensitive: isCaseInsensitiveFs() });

const EMPTY_PLANE: AgentPlane = {
  rows: [],
  roots: [],
  childSessions: 0,
  unplacedSessions: 0,
  shown: 0,
  total: 0,
  truncated: false,
  gaps: [],
  sessionsAreFloor: false,
  checkouts: 0,
  checkoutsFloor: false,
  live: 0,
  taskAttempts: null,
  tasksWatched: false,
  tasksFloor: false,
  attention: { needing: 0, unread: 0 },
  notifications: 0,
  requested: 0,
  read: 0,
  failed: 0,
  skipped: 0,
};

const EMPTY: HeaderPlane = {
  plane: EMPTY_PLANE,
  probes: [],
};

let projectPlaneFn: typeof import("./plane").projectAgentPlane | null = null;
let planePromise: Promise<typeof import("./plane").projectAgentPlane> | null = null;

function loadProjectAgentPlane(): Promise<typeof import("./plane").projectAgentPlane> {
  if (projectPlaneFn) return Promise.resolve(projectPlaneFn);
  if (!planePromise) {
    planePromise = import("./plane").then((mod) => {
      projectPlaneFn = mod.projectAgentPlane;
      return mod.projectAgentPlane;
    });
  }
  return planePromise;
}

export const headerAgentPlane: Readable<HeaderPlane> = readable(EMPTY, (set) => {
  let sessions: Parameters<typeof planeTerminals>[0] = [];
  let activity: ReadonlyMap<string, SessionActivity> = new Map();
  let directories: ReadonlyMap<string, string> = new Map();
  let probes: readonly PlaneProbe[] = [];
  let signature = "";
  let probesSeen: readonly PlaneProbe[] | null = null;
  let started = false;
  let disposed = false;

  const refresh = () => {
    if (!started || disposed) return;
    // Header pills (`repoAgentPill` in RepoTabBar and ViewBar) read presence
    // and attention reasons only — never `PlaneTerminal.title`. Normalizing
    // `title` here prevents 8–12 Hz OSC title updates from invalidating the
    // JSON signature and re-running `projectAgentPlane` across every open tab.
    const terminals = planeTerminals(sessions, activity, directories).map((t) =>
      t.title === t.label ? t : { ...t, title: t.label },
    );
    // Probes compare by identity (a sweep replaces the array); terminals by
    // value, because an unrelated output tick republishes the same facts.
    const next = `${JSON.stringify(terminals)}|${probes.length}`;
    if (next === signature && probesSeen === probes) return;
    signature = next;
    probesSeen = probes;
    if (terminals.length === 0 && probes.length === 0) {
      set(EMPTY);
      return;
    }
    if (projectPlaneFn) {
      set({ plane: projectPlaneFn({ probes, terminals, tasks: null, paths: paths() }), probes });
      return;
    }
    set({ plane: EMPTY_PLANE, probes });
    void loadProjectAgentPlane().then((project) => {
      if (disposed) return;
      const latestTerminals = planeTerminals(sessions, activity, directories).map((t) =>
        t.title === t.label ? t : { ...t, title: t.label },
      );
      set({ plane: project({ probes, terminals: latestTerminals, tasks: null, paths: paths() }), probes });
    });
  };

  const stops = [
    terminalSessions.subscribe((value) => { sessions = value; refresh(); }),
    sessionActivity.subscribeStructural((value) => { activity = value; refresh(); }),
    agentDirectories.subscribe((value) => { directories = value; refresh(); }),
    agentPlaneStore.subscribe((value) => { probes = value.probes; refresh(); }),
  ];
  started = true;
  refresh();
  return () => {
    disposed = true;
    for (const stop of stops) stop();
  };
});
