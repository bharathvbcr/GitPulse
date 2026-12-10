import { assertNoRawKeyMaterial } from "@waylode/crypto";
import { assertSecureRelayUrl, type PairedRelayHost } from "../client/noiseRelayTransport";

export const PAIRED_HOST_STORAGE_KEY = "waylode.paired_relay_host.v1";

export interface PairedHostStorage {
  load(): Promise<PairedRelayHost | null>;
  save(host: PairedRelayHost): Promise<void>;
  clear(): Promise<void>;
}

/**
 * Validates that a persisted or incoming `PairedRelayHost` contains ONLY public
 * certificate metadata (Opus M2) and a secure relay URL if present.
 */
export function validatePairedRelayHost(candidate: unknown): PairedRelayHost {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("Invalid PairedRelayHost: expected JSON object.");
  }
  assertNoRawKeyMaterial(candidate, "PairedRelayHost");
  const obj = candidate as Partial<PairedRelayHost>;
  if (typeof obj.hostId !== "string" || obj.hostId.trim().length === 0) {
    throw new Error("Invalid PairedRelayHost: missing hostId.");
  }
  if (typeof obj.remoteCertJson !== "string" || obj.remoteCertJson.trim().length === 0) {
    throw new Error("Invalid PairedRelayHost: missing remoteCertJson.");
  }
  let relayUrl: string | undefined;
  if (obj.relayUrl !== undefined) {
    if (typeof obj.relayUrl !== "string" || obj.relayUrl.trim().length === 0) {
      throw new Error("Invalid PairedRelayHost: relayUrl must be a non-empty string.");
    }
    assertSecureRelayUrl(obj.relayUrl);
    relayUrl = obj.relayUrl.trim();
  }
  const hostLabel =
    typeof obj.hostLabel === "string" && obj.hostLabel.trim().length > 0
      ? obj.hostLabel.trim()
      : undefined;
  const deviceCertJson =
    typeof obj.deviceCertJson === "string" && obj.deviceCertJson.trim().length > 0
      ? obj.deviceCertJson
      : undefined;

  return {
    hostId: obj.hostId.trim(),
    ...(hostLabel ? { hostLabel } : {}),
    ...(relayUrl ? { relayUrl } : {}),
    remoteCertJson: obj.remoteCertJson,
    ...(deviceCertJson ? { deviceCertJson } : {}),
  };
}

interface KeyValueBackend {
  getItem(key: string): Promise<string | null>;
  setItem(key: string, value: string): Promise<void>;
  removeItem(key: string): Promise<void>;
}

const inMemoryFallback = new Map<string, string>();

function resolveKeyValueBackend(): KeyValueBackend {
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const secureStore = require("expo-secure-store") as {
      getItemAsync?: (k: string) => Promise<string | null>;
      setItemAsync?: (k: string, v: string) => Promise<void>;
      deleteItemAsync?: (k: string) => Promise<void>;
    };
    if (
      typeof secureStore.getItemAsync === "function" &&
      typeof secureStore.setItemAsync === "function" &&
      typeof secureStore.deleteItemAsync === "function"
    ) {
      return {
        getItem: (k) => secureStore.getItemAsync!(k),
        setItem: (k, v) => secureStore.setItemAsync!(k, v),
        removeItem: (k) => secureStore.deleteItemAsync!(k),
      };
    }
  } catch {
    // expo-secure-store not installed in this runtime
  }

  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const asyncStorageMod = require("@react-native-async-storage/async-storage") as {
      default?: {
        getItem?: (k: string) => Promise<string | null>;
        setItem?: (k: string, v: string) => Promise<void>;
        removeItem?: (k: string) => Promise<void>;
      };
      getItem?: (k: string) => Promise<string | null>;
      setItem?: (k: string, v: string) => Promise<void>;
      removeItem?: (k: string) => Promise<void>;
    };
    const storage = asyncStorageMod.default ?? asyncStorageMod;
    if (
      typeof storage.getItem === "function" &&
      typeof storage.setItem === "function" &&
      typeof storage.removeItem === "function"
    ) {
      return {
        getItem: (k) => storage.getItem!(k),
        setItem: (k, v) => storage.setItem!(k, v),
        removeItem: (k) => storage.removeItem!(k),
      };
    }
  } catch {
    // AsyncStorage not installed in this runtime
  }

  const webStorage = (
    globalThis as unknown as {
      localStorage?: {
        getItem(k: string): string | null;
        setItem(k: string, v: string): void;
        removeItem(k: string): void;
      };
    }
  ).localStorage;
  if (webStorage) {
    return {
      getItem: async (k) => webStorage.getItem(k),
      setItem: async (k, v) => webStorage.setItem(k, v),
      removeItem: async (k) => webStorage.removeItem(k),
    };
  }

  return {
    getItem: async (k) => inMemoryFallback.get(k) ?? null,
    setItem: async (k, v) => {
      inMemoryFallback.set(k, v);
    },
    removeItem: async (k) => {
      inMemoryFallback.delete(k);
    },
  };
}

export function createPairedHostStorage(backend?: KeyValueBackend): PairedHostStorage {
  const resolve = () => backend ?? resolveKeyValueBackend();

  return {
    async load(): Promise<PairedRelayHost | null> {
      const raw = await resolve().getItem(PAIRED_HOST_STORAGE_KEY);
      if (!raw) return null;
      try {
        const parsed: unknown = JSON.parse(raw);
        return validatePairedRelayHost(parsed);
      } catch {
        // Corrupt or invalid persisted record fails closed.
        return null;
      }
    },

    async save(host: PairedRelayHost): Promise<void> {
      const validated = validatePairedRelayHost(host);
      await resolve().setItem(PAIRED_HOST_STORAGE_KEY, JSON.stringify(validated));
    },

    async clear(): Promise<void> {
      await resolve().removeItem(PAIRED_HOST_STORAGE_KEY);
    },
  };
}

export const defaultPairedHostStorage: PairedHostStorage = createPairedHostStorage();
