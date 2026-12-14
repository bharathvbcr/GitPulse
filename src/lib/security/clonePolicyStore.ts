import { writable } from "svelte/store";
import type { ClonePolicy } from "./types";

const STORAGE_KEY = "waylode.security.clonePolicy.v1";

export const DEFAULT_CLONE_POLICY: ClonePolicy = {
  stagingGateEnforced: true,
  skipLfsSmudgeDefault: true,
  blockSubmodulesByDefault: true,
};

function readStoredPolicy(): ClonePolicy {
  if (typeof localStorage === "undefined") return { ...DEFAULT_CLONE_POLICY };
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_CLONE_POLICY };
    const parsed = JSON.parse(raw) as Partial<ClonePolicy>;
    return {
      stagingGateEnforced: true,
      skipLfsSmudgeDefault:
        typeof parsed.skipLfsSmudgeDefault === "boolean"
          ? parsed.skipLfsSmudgeDefault
          : DEFAULT_CLONE_POLICY.skipLfsSmudgeDefault,
      blockSubmodulesByDefault:
        typeof parsed.blockSubmodulesByDefault === "boolean"
          ? parsed.blockSubmodulesByDefault
          : DEFAULT_CLONE_POLICY.blockSubmodulesByDefault,
    };
  } catch {
    return { ...DEFAULT_CLONE_POLICY };
  }
}

function persistPolicy(policy: ClonePolicy): void {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(policy));
  } catch {
    // Storage quota or restricted mode: keep in-memory state.
  }
}

const store = writable<ClonePolicy>(readStoredPolicy());

export const clonePolicyStore = {
  subscribe: store.subscribe,
  update(patch: Partial<Pick<ClonePolicy, "skipLfsSmudgeDefault" | "blockSubmodulesByDefault">>) {
    store.update((current) => {
      const next: ClonePolicy = {
        stagingGateEnforced: true,
        skipLfsSmudgeDefault: patch.skipLfsSmudgeDefault ?? current.skipLfsSmudgeDefault,
        blockSubmodulesByDefault: patch.blockSubmodulesByDefault ?? current.blockSubmodulesByDefault,
      };
      persistPolicy(next);
      return next;
    });
  },
  reset() {
    const next = { ...DEFAULT_CLONE_POLICY };
    persistPolicy(next);
    store.set(next);
  },
};
