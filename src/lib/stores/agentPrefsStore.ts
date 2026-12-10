import { writable } from "svelte/store";
import { isAgentFilter, type AgentFilter } from "../agents/plane";
import { isAgentGroupMode, type AgentGroupMode } from "../agents/viewModel";
import {
  flushRawPrefs,
  patchRawPrefs,
  prefBool,
  prefColumnKeys,
  readRawPrefs,
  seedSlicePrefs,
  subscribePrefsLifecycle,
} from "./interfacePrefsStorage";

export interface AgentPrefs {
  agentsHiddenColumns: string[];
  agentsCompact: boolean;
  agentsFilter: AgentFilter;
  agentsGroupByRepo: AgentGroupMode;
}

function freshAgentDefaults(): AgentPrefs {
  return {
    agentsHiddenColumns: [],
    agentsCompact: false,
    agentsFilter: "all",
    agentsGroupByRepo: "auto",
  };
}

function sanitizeAgentPrefs(raw: Record<string, unknown>): AgentPrefs {
  const defaults = freshAgentDefaults();
  return {
    agentsHiddenColumns: prefColumnKeys(
      raw.agentsHiddenColumns,
      defaults.agentsHiddenColumns,
    ),
    agentsCompact: prefBool(raw.agentsCompact, defaults.agentsCompact),
    agentsFilter: isAgentFilter(raw.agentsFilter)
      ? raw.agentsFilter
      : defaults.agentsFilter,
    agentsGroupByRepo: isAgentGroupMode(raw.agentsGroupByRepo)
      ? raw.agentsGroupByRepo
      : defaults.agentsGroupByRepo,
  };
}

function createAgentPrefsStore() {
  let current = sanitizeAgentPrefs(readRawPrefs().raw);
  seedSlicePrefs(current as unknown as Record<string, unknown>);
  const { subscribe, set } = writable<AgentPrefs>(current);

  subscribePrefsLifecycle((event) => {
    if (event.type === "storage") {
      current = sanitizeAgentPrefs(event.raw);
      seedSlicePrefs(current as unknown as Record<string, unknown>);
      set(current);
    } else if (event.type === "reset" || event.type === "restoreUserDefaults") {
      current = freshAgentDefaults();
      seedSlicePrefs(current as unknown as Record<string, unknown>);
      set(current);
    }
  });

  function patch(
    changes: Partial<AgentPrefs> | ((prefs: AgentPrefs) => Partial<AgentPrefs>),
  ) {
    const partial = typeof changes === "function" ? changes(current) : changes;
    const keys = Object.keys(partial) as (keyof AgentPrefs)[];
    if (keys.every((key) => Object.is(current[key], partial[key]))) return;
    current = { ...current, ...partial };
    set(current);
    patchRawPrefs(partial as Record<string, unknown>);
  }

  return {
    subscribe,
    flush: () => flushRawPrefs(),
    toggleAgentsColumn: (key: string) =>
      patch((prefs) => ({
        agentsHiddenColumns: prefs.agentsHiddenColumns.includes(key)
          ? prefs.agentsHiddenColumns.filter((column) => column !== key)
          : [...prefs.agentsHiddenColumns, key],
      })),
    showAllAgentsColumns: () => patch({ agentsHiddenColumns: [] }),
    toggleAgentsCompact: () =>
      patch((prefs) => ({ agentsCompact: !prefs.agentsCompact })),
    setAgentsFilter: (agentsFilter: AgentFilter) => patch({ agentsFilter }),
    setAgentsGroupByRepo: (mode: AgentGroupMode) =>
      patch({ agentsGroupByRepo: isAgentGroupMode(mode) ? mode : "auto" }),
    reset: () => {
      patch(freshAgentDefaults());
    },
  };
}

export const agentPrefsStore = createAgentPrefsStore();
