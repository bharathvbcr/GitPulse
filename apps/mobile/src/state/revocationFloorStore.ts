/**
 * Lightweight per-account monotonic `min_revocation_version` floor storage for mobile.
 *
 * Persists the highest verified `SignedRevocationList.version` across app restarts
 * using JS-accessible app storage (SecureStore -> AsyncStorage -> localStorage ->
 * process-local fallback in Node/Vitest), and never allows the floor to regress.
 */

export interface RevocationFloorStorageAdapter {
  getItem(key: string): Promise<string | null> | string | null;
  setItem(key: string, value: string): Promise<void> | void;
  removeItem?(key: string): Promise<void> | void;
}

export interface RevocationFloorStore {
  getFloor(accountKey?: string): Promise<number>;
  advanceFloor(version: number, accountKey?: string): Promise<number>;
}

const STORAGE_KEY_PREFIX = "waylode.revocation_floor.v1.";
const DEFAULT_ACCOUNT_KEY = "default";

const fallbackMemoryStore = new Map<string, string>();
let injectedAdapterForTests: RevocationFloorStorageAdapter | null = null;

function normalizeAccountKey(accountKey?: string): string {
  const trimmed = accountKey?.trim() ?? "";
  if (!trimmed) {
    return DEFAULT_ACCOUNT_KEY;
  }
  return trimmed.replace(/[^a-zA-Z0-9._-]/g, "_").slice(0, 128) || DEFAULT_ACCOUNT_KEY;
}

function storageKeyForAccount(accountKey?: string): string {
  return `${STORAGE_KEY_PREFIX}${normalizeAccountKey(accountKey)}`;
}

function parseFloor(raw: string | null | undefined): number {
  if (typeof raw !== "string") return 0;
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return 0;
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed) || parsed < 0) return 0;
  return parsed;
}

function resolveDefaultAdapter(): RevocationFloorStorageAdapter {
  if (injectedAdapterForTests) {
    return injectedAdapterForTests;
  }
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const secureStore = require("expo-secure-store") as {
      getItemAsync?: (key: string) => Promise<string | null>;
      setItemAsync?: (key: string, value: string) => Promise<void>;
      deleteItemAsync?: (key: string) => Promise<void>;
    };
    if (
      typeof secureStore.getItemAsync === "function" &&
      typeof secureStore.setItemAsync === "function"
    ) {
      return {
        getItem: (key) => secureStore.getItemAsync!(key),
        setItem: (key, value) => secureStore.setItemAsync!(key, value),
        removeItem: (key) => secureStore.deleteItemAsync?.(key),
      };
    }
  } catch {
    // expo-secure-store not installed; fall through.
  }

  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const asyncStorageMod = require("@react-native-async-storage/async-storage") as {
      default?: {
        getItem?: (key: string) => Promise<string | null>;
        setItem?: (key: string, value: string) => Promise<void>;
        removeItem?: (key: string) => Promise<void>;
      };
      getItem?: (key: string) => Promise<string | null>;
      setItem?: (key: string, value: string) => Promise<void>;
      removeItem?: (key: string) => Promise<void>;
    };
    const storage = asyncStorageMod.default ?? asyncStorageMod;
    if (typeof storage.getItem === "function" && typeof storage.setItem === "function") {
      return {
        getItem: (key) => storage.getItem!(key),
        setItem: (key, value) => storage.setItem!(key, value),
        removeItem: (key) => storage.removeItem?.(key),
      };
    }
  } catch {
    // AsyncStorage not installed; fall through.
  }

  const g = globalThis as unknown as {
    localStorage?: {
      getItem(key: string): string | null;
      setItem(key: string, value: string): void;
      removeItem?(key: string): void;
    };
  };
  if (
    g.localStorage &&
    typeof g.localStorage.getItem === "function" &&
    typeof g.localStorage.setItem === "function"
  ) {
    return {
      getItem: (key) => g.localStorage!.getItem(key),
      setItem: (key, value) => g.localStorage!.setItem(key, value),
      removeItem: (key) => g.localStorage!.removeItem?.(key),
    };
  }

  return {
    getItem(key) {
      return fallbackMemoryStore.get(key) ?? null;
    },
    setItem(key, value) {
      fallbackMemoryStore.set(key, value);
    },
    removeItem(key) {
      fallbackMemoryStore.delete(key);
    },
  };
}

/**
 * Creates a monotonic per-account revocation floor store backed by `adapter`
 * (or the runtime default storage adapter when omitted).
 */
export function createRevocationFloorStore(
  adapter?: RevocationFloorStorageAdapter,
): RevocationFloorStore {
  const memoryFloors = new Map<string, number>();

  const getAdapter = (): RevocationFloorStorageAdapter => adapter ?? resolveDefaultAdapter();

  return {
    async getFloor(accountKey?: string): Promise<number> {
      const storageKey = storageKeyForAccount(accountKey);
      const cached = memoryFloors.get(storageKey) ?? 0;
      try {
        const storedRaw = await getAdapter().getItem(storageKey);
        const stored = parseFloor(storedRaw);
        const effective = Math.max(cached, stored);
        if (effective > cached) {
          memoryFloors.set(storageKey, effective);
        }
        return effective;
      } catch {
        return cached;
      }
    },

    async advanceFloor(version: number, accountKey?: string): Promise<number> {
      if (!Number.isSafeInteger(version) || version < 0) {
        throw new Error(
          `Fail-closed: Invalid revocation floor version "${String(version)}". Expected a non-negative safe integer.`,
        );
      }
      const storageKey = storageKeyForAccount(accountKey);
      const current = await this.getFloor(accountKey);
      if (version <= current) {
        return current;
      }
      await getAdapter().setItem(storageKey, String(version));
      memoryFloors.set(storageKey, version);
      return version;
    },
  };
}

export const defaultRevocationFloorStore: RevocationFloorStore = createRevocationFloorStore();

export async function getRevocationFloor(accountKey?: string): Promise<number> {
  return defaultRevocationFloorStore.getFloor(accountKey);
}

export async function advanceRevocationFloor(
  version: number,
  accountKey?: string,
): Promise<number> {
  return defaultRevocationFloorStore.advanceFloor(version, accountKey);
}

/**
 * Test-only hook for injecting a deterministic storage adapter (or resetting fallback state).
 */
export function __setRevocationFloorStorageForTests(
  adapter: RevocationFloorStorageAdapter | null,
): void {
  injectedAdapterForTests = adapter;
  if (adapter === null) {
    fallbackMemoryStore.clear();
  }
}
