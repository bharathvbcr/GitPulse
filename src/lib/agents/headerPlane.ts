/**
 * The Agents plane as the header reads it: one projection shared by the view
 * bar's Agents pill and every repository tab's attention mark.
 *
 * It is the plane the Agents surface projects (`projectAgentPlane`) over the
 * same stores, minus task attempts (`tasks: null`: the header does not watch
 * the board). The projector itself (`./plane`) loads lazily once any terminal
 * session or agent sweep probe exists so cold startup stays free of the 65 KB
 * plane projector.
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

type ProjectFn = typeof import("./plane").projectAgentPlane;
let cachedProjector: ProjectFn | null = null;
let projectorPromise: Promise<ProjectFn> | null = null;

function loadProjector(): Promise<ProjectFn> {
  if (!projectorPromise) {
    projectorPromise = import("./plane")
      .then((mod) => {
        cachedProjector = mod.projectAgentPlane;
        return mod.projectAgentPlane;
      })
      .catch((err) => {
        projectorPromise = null;
        throw err;
      });
  }
  return projectorPromise;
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

  let hasEmitted = false;

  const refresh = () => {
    if (!started || disposed) return;
    const terminals = planeTerminals(sessions, activity, directories).map((t) =>
      t.title === t.label ? t : { ...t, title: t.label },
    );
    const next = `${JSON.stringify(terminals)}|${probes.length}`;
    if (next === signature && probesSeen === probes) return;
    signature = next;
    probesSeen = probes;
    if (terminals.length === 0 && probes.length === 0) {
      hasEmitted = true;
      set(EMPTY);
      return;
    }
    if (cachedProjector) {
      hasEmitted = true;
      set({ plane: cachedProjector({ probes, terminals, tasks: null, paths: paths() }), probes });
      return;
    }
    if (hasEmitted) {
      set({ plane: EMPTY_PLANE, probes });
    } else {
      hasEmitted = true;
    }
    void loadProjector().then((project) => {
      if (disposed) return;
      const latestTerminals = planeTerminals(sessions, activity, directories).map((t) =>
        t.title === t.label ? t : { ...t, title: t.label },
      );
      set({ plane: project({ probes, terminals: latestTerminals, tasks: null, paths: paths() }), probes });
    }).catch(() => {});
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
