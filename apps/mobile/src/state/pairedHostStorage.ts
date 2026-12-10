import { assertNoRawKeyMaterial } from "@waylode/crypto";
import { assertSecureRelayUrl, type PairedRelayHost } from "../client/noiseRelayTransport";

export const PAIRED_HOST_STORAGE_KEY = "waylode.paired_relay_host.v1";

export interface PairedHostStorage {
  load(): Promise<PairedRelayHost | null>;
  save(host: PairedRelayHost): Promise<void>;
  clear(): Promise<void>;
}

interface ExpoSecureStoreLike {
  getItemAsync(key: string): Promise<string | null>;
  setItemAsync(key: string, value: string, options?: Record<string, unknown>): Promise<void>;
  deleteItemAsync(key: string): Promise<void>;
  AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY?: unknown;
}

/**
 * Validates that a `PairedRelayHost` record contains strictly public metadata
 * and certificates (Opus M2: zero raw private keys) and a secure relay URL.
 */
export function validatePairedRelayHost(candidate: unknown): PairedRelayHost {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("Invalid PairedRelayHost: expected JSON object.");
  }
  assertNoRawKeyMaterial(candidate, "PairedRelayHost");
  const rec = candidate as Record<string, unknown>;
  if (typeof rec.hostId !== "string" || rec.hostId.trim().length === 0) {
    throw new Error("Invalid PairedRelayHost: missing hostId.");
  }
  if (typeof rec.remoteCertJson !== "string" || rec.remoteCertJson.trim().length === 0) {
    throw new Error("Invalid PairedRelayHost: missing remoteCertJson.");
  }
  if (rec.relayUrl !== undefined) {
    if (typeof rec.relayUrl !== "string" || rec.relayUrl.trim().length === 0) {
      throw new Error("Invalid PairedRelayHost: relayUrl must be a non-empty string.");
    }
    assertSecureRelayUrl(rec.relayUrl);
  }
  if (rec.deviceCertJson !== undefined && typeof rec.deviceCertJson !== "string") {
    throw new Error("Invalid PairedRelayHost: deviceCertJson must be a string.");
  }
  if (rec.hostLabel !== undefined && typeof rec.hostLabel !== "string") {
    throw new Error("Invalid PairedRelayHost: hostLabel must be a string.");
  }

  return {
    hostId: rec.hostId,
    hostLabel: rec.hostLabel,
    relayUrl: rec.relayUrl,
    remoteCertJson: rec.remoteCertJson,
    deviceCertJson: rec.deviceCertJson,
  };
}

function resolveExpoSecureStore(): ExpoSecureStoreLike | null {
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const mod = require("expo-secure-store") as ExpoSecureStoreLike | undefined;
    if (
      mod &&
      typeof mod.getItemAsync === "function" &&
      typeof mod.setItemAsync === "function" &&
      typeof mod.deleteItemAsync === "function"
    ) {
      return mod;
    }
  } catch {
    // expo-secure-store unavailable outside native Expo runtime
  }
  return null;
}

/**
 * OS-backed secure storage adapter for `PairedRelayHost` (iOS Keychain / Android Keystore
 * via `expo-secure-store`). Stores ONLY public certificates and host metadata (Opus M2).
 * Never falls back to unencrypted JS storage.
 */
export function createSecurePairedHostStorage(
  secureStoreOverride?: ExpoSecureStoreLike | null,
): PairedHostStorage {
  const getStore = () =>
    secureStoreOverride !== undefined ? secureStoreOverride : resolveExpoSecureStore();

  return {
    async load(): Promise<PairedRelayHost | null> {
      const store = getStore();
      if (!store) return null;
      const raw = await store.getItemAsync(PAIRED_HOST_STORAGE_KEY);
      if (!raw) return null;
      try {
        const parsed = JSON.parse(raw) as unknown;
        return validatePairedRelayHost(parsed);
      } catch {
        // Corrupt or invalid stored host fails closed to unpaired.
        return null;
      }
    },

    async save(host: PairedRelayHost): Promise<void> {
      const validated = validatePairedRelayHost(host);
      const store = getStore();
      if (!store) return;
      const options =
        store.AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY !== undefined
          ? { keychainAccessible: store.AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY }
          : undefined;
      await store.setItemAsync(PAIRED_HOST_STORAGE_KEY, JSON.stringify(validated), options);
    },

    async clear(): Promise<void> {
      const store = getStore();
      if (!store) return;
      await store.deleteItemAsync(PAIRED_HOST_STORAGE_KEY);
    },
  };
}

/**
 * Deterministic in-memory `PairedHostStorage` for unit tests.
 */
export function createInMemoryPairedHostStorage(
  initial: PairedRelayHost | null = null,
): PairedHostStorage {
  let current: string | null = initial ? JSON.stringify(validatePairedRelayHost(initial)) : null;
  return {
    async load(): Promise<PairedRelayHost | null> {
      if (!current) return null;
      return validatePairedRelayHost(JSON.parse(current));
    },
    async save(host: PairedRelayHost): Promise<void> {
      const validated = validatePairedRelayHost(host);
      current = JSON.stringify(validated);
    },
    async clear(): Promise<void> {
      current = null;
    },
  };
}
