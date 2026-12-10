import { assertNoRawKeyMaterial } from "@waylode/crypto";
import { assertSecureRelayUrl, type PairedRelayHost } from "../client/noiseRelayTransport";

export const PAIRED_HOST_STORAGE_KEY = "gitpulse.paired_relay_host.v1";

export interface SecureStoreAdapter {
  getItemAsync(key: string): Promise<string | null>;
  setItemAsync(key: string, value: string): Promise<void>;
  deleteItemAsync(key: string): Promise<void>;
}

export interface PairedHostStore {
  loadPairedHost(): Promise<PairedRelayHost | null>;
  savePairedHost(host: PairedRelayHost): Promise<void>;
  clearPairedHost(): Promise<void>;
}

let injectedAdapterForTests: SecureStoreAdapter | null = null;

/**
 * Test-only hook for injecting an in-memory SecureStore adapter in Vitest.
 */
export function __setSecureStoreAdapterForTests(adapter: SecureStoreAdapter | null): void {
  injectedAdapterForTests = adapter;
}

function resolveDefaultSecureStore(): SecureStoreAdapter {
  if (injectedAdapterForTests) {
    return injectedAdapterForTests;
  }
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  return require("expo-secure-store") as SecureStoreAdapter;
}

function sanitizePairedRelayHost(candidate: unknown): PairedRelayHost {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("Invalid PairedRelayHost: expected JSON object.");
  }
  assertNoRawKeyMaterial(candidate, "PairedRelayHost");

  const obj = candidate as Record<string, unknown>;
  if (typeof obj.hostId !== "string" || obj.hostId.trim().length === 0) {
    throw new Error('Invalid PairedRelayHost: missing non-empty "hostId".');
  }
  if (typeof obj.remoteCertJson !== "string" || obj.remoteCertJson.trim().length === 0) {
    throw new Error('Invalid PairedRelayHost: missing non-empty "remoteCertJson".');
  }
  if (obj.hostLabel !== undefined && typeof obj.hostLabel !== "string") {
    throw new Error('Invalid PairedRelayHost: "hostLabel" must be a string.');
  }
  if (obj.relayUrl !== undefined) {
    if (typeof obj.relayUrl !== "string") {
      throw new Error('Invalid PairedRelayHost: "relayUrl" must be a string.');
    }
    assertSecureRelayUrl(obj.relayUrl);
  }
  if (obj.deviceCertJson !== undefined && typeof obj.deviceCertJson !== "string") {
    throw new Error('Invalid PairedRelayHost: "deviceCertJson" must be a string.');
  }

  return {
    hostId: obj.hostId.trim(),
    ...(obj.hostLabel && obj.hostLabel.trim().length > 0
      ? { hostLabel: obj.hostLabel.trim() }
      : {}),
    ...(obj.relayUrl ? { relayUrl: obj.relayUrl.trim() } : {}),
    remoteCertJson: obj.remoteCertJson,
    ...(obj.deviceCertJson ? { deviceCertJson: obj.deviceCertJson } : {}),
  };
}

/**
 * Creates a `PairedRelayHost` persistence helper backed by `expo-secure-store`.
 *
 * Security invariants:
 * - Only public host metadata and signed DeviceCertificate v2 JSON are persisted.
 * - Private key material is rejected by `assertNoRawKeyMaterial` before touching storage.
 * - Relay URLs must satisfy `assertSecureRelayUrl`.
 * - Corrupt or invalid persisted records fail closed to `null` on load.
 */
export function createPairedHostStore(adapter?: SecureStoreAdapter): PairedHostStore {
  const getAdapter = (): SecureStoreAdapter => adapter ?? resolveDefaultSecureStore();

  return {
    async loadPairedHost(): Promise<PairedRelayHost | null> {
      let raw: string | null;
      try {
        raw = await getAdapter().getItemAsync(PAIRED_HOST_STORAGE_KEY);
      } catch {
        return null;
      }
      if (!raw) {
        return null;
      }
      try {
        const parsed = JSON.parse(raw) as unknown;
        return sanitizePairedRelayHost(parsed);
      } catch {
        return null;
      }
    },

    async savePairedHost(host: PairedRelayHost): Promise<void> {
      const sanitized = sanitizePairedRelayHost(host);
      await getAdapter().setItemAsync(PAIRED_HOST_STORAGE_KEY, JSON.stringify(sanitized));
    },

    async clearPairedHost(): Promise<void> {
      await getAdapter().deleteItemAsync(PAIRED_HOST_STORAGE_KEY);
    },
  };
}

const defaultStore = createPairedHostStore();

export function loadPairedHost(): Promise<PairedRelayHost | null> {
  return defaultStore.loadPairedHost();
}

export function savePairedHost(host: PairedRelayHost): Promise<void> {
  return defaultStore.savePairedHost(host);
}

export function clearPairedHost(): Promise<void> {
  return defaultStore.clearPairedHost();
}
