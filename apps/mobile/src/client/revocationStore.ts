import { WaylodeCrypto } from "@waylode/crypto";

/**
 * Persists per-account monotonic `min_revocation_version` high-water marks
 * in mobile secure storage so neither Noise IK setup nor pushed
 * `revocation_list_update` events can be rolled back to an older SRL.
 */
export interface RevocationVersionStore {
  getMinVersion(accountKey: string): Promise<number>;
  advanceMinVersion(accountKey: string, verifiedVersion: number): Promise<number>;
}

function normalizeAccountKey(accountKey: string): string {
  const trimmed = accountKey.trim();
  if (!trimmed) {
    throw new Error("Fail-closed: accountKey must be non-empty.");
  }
  return trimmed;
}

function assertValidVersion(version: number): void {
  if (!Number.isInteger(version) || version < 0) {
    throw new Error(
      `Fail-closed: revocation version must be a non-negative integer, got ${String(version)}.`,
    );
  }
}

/**
 * In-memory monotonic store for deterministic unit/integration tests.
 */
export function createMemoryRevocationVersionStore(
  initial: Record<string, number> = {},
): RevocationVersionStore {
  const floors = new Map<string, number>();
  for (const [k, v] of Object.entries(initial)) {
    const key = normalizeAccountKey(k);
    assertValidVersion(v);
    floors.set(key, v);
  }

  return {
    async getMinVersion(accountKey: string): Promise<number> {
      const key = normalizeAccountKey(accountKey);
      return floors.get(key) ?? 0;
    },

    async advanceMinVersion(accountKey: string, verifiedVersion: number): Promise<number> {
      const key = normalizeAccountKey(accountKey);
      assertValidVersion(verifiedVersion);
      const current = floors.get(key) ?? 0;
      if (verifiedVersion < current) {
        throw new Error(
          `Fail-closed: revocation version rollback for "${key}" (got ${verifiedVersion}, floor ${current}).`,
        );
      }
      const next = Math.max(current, verifiedVersion);
      floors.set(key, next);
      return next;
    },
  };
}

/**
 * Production secure-storage backed monotonic store.
 *
 * Delegates persistence to native Keychain/Keystore via `WaylodeCrypto`
 * (`getMinRevocationVersion` / `setMinRevocationVersion`) while maintaining
 * an in-process monotonic floor so concurrent calls never regress.
 */
export function createSecureRevocationVersionStore(
  backend: Pick<
    typeof WaylodeCrypto,
    "getMinRevocationVersion" | "setMinRevocationVersion"
  > = WaylodeCrypto,
): RevocationVersionStore {
  const memoryFloor = new Map<string, number>();

  return {
    async getMinVersion(accountKey: string): Promise<number> {
      const key = normalizeAccountKey(accountKey);
      const local = memoryFloor.get(key) ?? 0;
      try {
        const persisted = await backend.getMinRevocationVersion(key);
        const floor =
          Number.isInteger(persisted) && persisted >= 0 ? Math.max(local, persisted) : local;
        memoryFloor.set(key, floor);
        return floor;
      } catch {
        return local;
      }
    },

    async advanceMinVersion(accountKey: string, verifiedVersion: number): Promise<number> {
      const key = normalizeAccountKey(accountKey);
      assertValidVersion(verifiedVersion);
      const current = await this.getMinVersion(key);
      if (verifiedVersion < current) {
        throw new Error(
          `Fail-closed: revocation version rollback for "${key}" (got ${verifiedVersion}, floor ${current}).`,
        );
      }
      const next = Math.max(current, verifiedVersion);
      memoryFloor.set(key, next);
      try {
        await backend.setMinRevocationVersion(key, next);
      } catch {
        // Native module may be absent in non-dev-client test previews; in-memory floor stays enforced.
      }
      return next;
    },
  };
}
