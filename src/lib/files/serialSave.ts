export interface KeyedSerialQueue {
  run<T>(key: string, operation: () => Promise<T>): Promise<T>;
  /** Waits for the accepted operations on one key, a key set, or every key. */
  whenIdle(key?: string | readonly string[]): Promise<void>;
  readonly pending: number;
}

export interface LatestOwnerLease {
  readonly key: string;
  isCurrent(): boolean;
  release(): void;
}

export interface LatestOwnerRegistry<T> {
  claim(key: string, owner: T): LatestOwnerLease;
  current(key: string): T | undefined;
}

export type SaveLifecyclePhase = "start" | "finish";
type SaveLifecycleListener = (key: string, phase: SaveLifecyclePhase) => void;

const saveLifecycleListeners = new Set<SaveLifecycleListener>();
const remoteInFlightSaves = new Map<string, { promise: Promise<void>; resolve: () => void }>();

export function onFileSaveLifecycle(listener: SaveLifecycleListener): () => void {
  saveLifecycleListeners.add(listener);
  return () => {
    saveLifecycleListeners.delete(listener);
  };
}

/** Records a sibling window starting or finishing a disk save on `key`. */
export function noteRemoteFileSave(key: string, phase: SaveLifecyclePhase): void {
  if (phase === "start") {
    if (!remoteInFlightSaves.has(key)) {
      let resolve!: () => void;
      const promise = new Promise<void>((r) => {
        resolve = r;
      });
      remoteInFlightSaves.set(key, { promise, resolve });
    }
    return;
  }
  const entry = remoteInFlightSaves.get(key);
  if (entry) {
    remoteInFlightSaves.delete(key);
    entry.resolve();
  }
}

export function clearRemoteFileSavesForTests(): void {
  for (const entry of remoteInFlightSaves.values()) {
    entry.resolve();
  }
  remoteInFlightSaves.clear();
}

/**
 * Build a collision-free queue key from the canonical repository and its
 * repository-relative file path. Length prefixes avoid relying on a separator
 * that either input might itself contain.
 */
export function fileSaveKey(repoPath: string, filePath: string): string {
  return `${repoPath.length}:${repoPath}${filePath.length}:${filePath}`;
}

/**
 * Serializes operations per key while allowing unrelated keys to proceed.
 * A rejected operation is observed by the internal tail but still rejects its
 * caller; the next operation must not be poisoned by an earlier disk error.
 */
export function createKeyedSerialQueue(options?: { coordinateCrossWindow?: boolean }): KeyedSerialQueue {
  const tails = new Map<string, Promise<void>>();
  const coordinate = options?.coordinateCrossWindow === true;

  function currentTails(keys?: readonly string[]): Promise<void>[] {
    if (keys === undefined) {
      const all = [...tails.values()];
      if (coordinate) {
        for (const remote of remoteInFlightSaves.values()) all.push(remote.promise);
      }
      return all;
    }

    const observed: Promise<void>[] = [];
    for (const key of new Set(keys)) {
      const tail = tails.get(key);
      if (tail) observed.push(tail);
      if (coordinate) {
        const remote = remoteInFlightSaves.get(key);
        if (remote) observed.push(remote.promise);
      }
    }
    return observed;
  }

  async function waitForKeys(keys?: readonly string[]): Promise<void> {
    while (true) {
      const observed = new Set(currentTails(keys));
      if (observed.size === 0) return;
      await Promise.all(observed);
      // Include work accepted on any target while the snapshot was settling,
      // but do not spin on resolved tails awaiting caller cleanup microtasks.
      if (currentTails(keys).every((tail) => observed.has(tail))) return;
    }
  }

  return {
    run<T>(key: string, operation: () => Promise<T>): Promise<T> {
      const previous = tails.get(key) ?? Promise.resolve();
      const task = previous
        .catch(() => undefined)
        .then(async () => {
          if (coordinate) {
            const remote = remoteInFlightSaves.get(key);
            if (remote) await remote.promise;
            for (const listener of saveLifecycleListeners) listener(key, "start");
          }
          try {
            return await operation();
          } finally {
            if (coordinate) {
              for (const listener of saveLifecycleListeners) listener(key, "finish");
            }
          }
        });
      const tail = task.then(
        () => undefined,
        () => undefined,
      );
      tails.set(key, tail);
      return task.finally(() => {
        if (tails.get(key) === tail) tails.delete(key);
      });
    },
    whenIdle(key?: string | readonly string[]): Promise<void> {
      if (typeof key === "string") return waitForKeys([key]);
      return waitForKeys(key);
    },
    get pending(): number {
      return tails.size + (coordinate ? remoteInFlightSaves.size : 0);
    },
  };
}

/** Process-lifetime coordinator shared by remounted editors, detached windows, and app exit. */
export const editorFileSaveQueue = createKeyedSerialQueue({ coordinateCrossWindow: true });

/**
 * Tracks the newest live UI owner for each repository. A stale lease can be
 * released safely after a replacement has claimed the same key; it can never
 * remove or impersonate that replacement.
 */
export function createLatestOwnerRegistry<T>(): LatestOwnerRegistry<T> {
  const owners = new Map<string, { token: symbol; owner: T }>();

  return {
    claim(key: string, owner: T): LatestOwnerLease {
      const token = Symbol(key);
      owners.set(key, { token, owner });
      return {
        key,
        isCurrent: () => owners.get(key)?.token === token,
        release: () => {
          if (owners.get(key)?.token === token) owners.delete(key);
        },
      };
    },
    current(key: string): T | undefined {
      return owners.get(key)?.owner;
    },
  };
}
