/**
 * Monotonic high-water mark storage for Account-SRL and Org-SRL versions.
 *
 * Security invariants:
 * - Persists `min_revocation_version` per account and `min_org_revocation_version` per org
 *   in platform secure storage (iOS Keychain / Android Keystore via `expo-secure-store`).
 * - Strictly monotonic: a stored version floor may NEVER decrease.
 * - Fails closed if platform secure storage throws or returns a corrupted non-integer value.
 */

export interface EnterpriseOrgRevocationPolicy {
  readonly orgId: string;
  readonly orgPubEd25519B64: string;
}

export interface RevocationFloorStorage {
  getMinRevocationVersion(accountId: string): Promise<number>;
  setMinRevocationVersion(accountId: string, version: number): Promise<void>;
  getMinOrgRevocationVersion(orgId: string): Promise<number>;
  setMinOrgRevocationVersion(orgId: string, version: number): Promise<void>;
}

export interface SecureStoreBackend {
  getItemAsync(key: string): Promise<string | null>;
  setItemAsync(key: string, value: string): Promise<void>;
}

const ACCOUNT_FLOOR_PREFIX = "waylode.srl.min_version.";
const ORG_FLOOR_PREFIX = "waylode.org_srl.min_version.";

function sanitizeStorageKeySegment(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) {
    throw new Error("Fail-closed: Revocation floor scope identifier must be non-empty.");
  }
  return trimmed.replace(/[^A-Za-z0-9._-]/g, "_");
}

function parsePersistedVersion(raw: string | null | undefined, label: string): number {
  if (raw === null || raw === undefined) {
    return 0;
  }
  if (!/^\d+$/.test(raw)) {
    throw new Error(
      `Fail-closed: Corrupted persisted revocation floor for ${label}: "${raw}".`,
    );
  }
  const parsed = Number.parseInt(raw, 10);
  if (!Number.isSafeInteger(parsed) || parsed < 0) {
    throw new Error(
      `Fail-closed: Out-of-range persisted revocation floor for ${label}: "${raw}".`,
    );
  }
  return parsed;
}

function assertValidVersion(version: number, label: string): void {
  if (!Number.isSafeInteger(version) || version < 0) {
    throw new Error(
      `Fail-closed: Invalid revocation version for ${label}: ${String(version)}.`,
    );
  }
}

/**
 * Pure-TypeScript monotonic in-memory store for tests and isolated harnesses.
 */
export class InMemoryRevocationFloorStore implements RevocationFloorStorage {
  private readonly accountFloors = new Map<string, number>();
  private readonly orgFloors = new Map<string, number>();

  async getMinRevocationVersion(accountId: string): Promise<number> {
    const key = sanitizeStorageKeySegment(accountId);
    return this.accountFloors.get(key) ?? 0;
  }

  async setMinRevocationVersion(accountId: string, version: number): Promise<void> {
    const key = sanitizeStorageKeySegment(accountId);
    assertValidVersion(version, `account:${key}`);
    const current = this.accountFloors.get(key) ?? 0;
    if (version > current) {
      this.accountFloors.set(key, version);
    }
  }

  async getMinOrgRevocationVersion(orgId: string): Promise<number> {
    const key = sanitizeStorageKeySegment(orgId);
    return this.orgFloors.get(key) ?? 0;
  }

  async setMinOrgRevocationVersion(orgId: string, version: number): Promise<void> {
    const key = sanitizeStorageKeySegment(orgId);
    assertValidVersion(version, `org:${key}`);
    const current = this.orgFloors.get(key) ?? 0;
    if (version > current) {
      this.orgFloors.set(key, version);
    }
  }
}

function resolveDefaultSecureStore(): SecureStoreBackend {
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const mod = require("expo-secure-store") as Partial<SecureStoreBackend>;
    if (typeof mod.getItemAsync === "function" && typeof mod.setItemAsync === "function") {
      return {
        getItemAsync: mod.getItemAsync.bind(mod),
        setItemAsync: mod.setItemAsync.bind(mod),
      };
    }
  } catch {
    // Handled fail-closed below
  }
  throw new Error(
    "Fail-closed: Platform secure storage (expo-secure-store) is unavailable; cannot persist monotonic SRL floor.",
  );
}

/**
 * Creates a fail-closed `RevocationFloorStorage` backed by platform secure storage
 * (`expo-secure-store` on iOS Keychain / Android Keystore, or an injected test backend).
 */
export function createPlatformSecureRevocationFloorStore(
  backend?: SecureStoreBackend,
): RevocationFloorStorage {
  const getBackend = (): SecureStoreBackend => backend ?? resolveDefaultSecureStore();

  return {
    async getMinRevocationVersion(accountId: string): Promise<number> {
      const seg = sanitizeStorageKeySegment(accountId);
      const raw = await getBackend().getItemAsync(`${ACCOUNT_FLOOR_PREFIX}${seg}`);
      return parsePersistedVersion(raw, `account:${seg}`);
    },

    async setMinRevocationVersion(accountId: string, version: number): Promise<void> {
      const seg = sanitizeStorageKeySegment(accountId);
      assertValidVersion(version, `account:${seg}`);
      const key = `${ACCOUNT_FLOOR_PREFIX}${seg}`;
      const store = getBackend();
      const current = parsePersistedVersion(await store.getItemAsync(key), `account:${seg}`);
      if (version > current) {
        await store.setItemAsync(key, String(version));
      }
    },

    async getMinOrgRevocationVersion(orgId: string): Promise<number> {
      const seg = sanitizeStorageKeySegment(orgId);
      const raw = await getBackend().getItemAsync(`${ORG_FLOOR_PREFIX}${seg}`);
      return parsePersistedVersion(raw, `org:${seg}`);
    },

    async setMinOrgRevocationVersion(orgId: string, version: number): Promise<void> {
      const seg = sanitizeStorageKeySegment(orgId);
      assertValidVersion(version, `org:${seg}`);
      const key = `${ORG_FLOOR_PREFIX}${seg}`;
      const store = getBackend();
      const current = parsePersistedVersion(await store.getItemAsync(key), `org:${seg}`);
      if (version > current) {
        await store.setItemAsync(key, String(version));
      }
    },
  };
}
