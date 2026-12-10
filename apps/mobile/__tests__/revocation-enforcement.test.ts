import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import {
  createPlatformSecureRevocationFloorStore,
  InMemoryRevocationFloorStore,
  type SecureStoreBackend,
} from "../src/client/revocationFloorStore";
import type {
  OrgSignedRevocationList,
  SignedRevocationList,
} from "../src/protocol/types";

const NOW_MS = 1_700_000_000_000;
const NOW_SEC = Math.floor(NOW_MS / 1000);

function makeAccountSrl(overrides?: Partial<SignedRevocationList>): SignedRevocationList {
  return {
    version: 5,
    issued_at: NOW_SEC - 60,
    expires_at: NOW_SEC + 3600,
    revoked_device_ids: [],
    identity_sig_b64: "validIdentitySig==",
    ...overrides,
  };
}

function makeOrgSrl(overrides?: Partial<OrgSignedRevocationList>): OrgSignedRevocationList {
  return {
    org_id: "org-acme",
    key_id: "org-key-1",
    version: 3,
    issued_at: NOW_SEC - 60,
    expires_at: NOW_SEC + 3600,
    revoked_device_ids: [],
    org_sig_b64: "validOrgSig==",
    ...overrides,
  };
}

describe("RevocationFloorStore monotonic persistence", () => {
  it("persists strictly monotonic account and org version floors in secure storage", async () => {
    const map = new Map<string, string>();
    const backend: SecureStoreBackend = {
      async getItemAsync(key) {
        return map.get(key) ?? null;
      },
      async setItemAsync(key, value) {
        map.set(key, value);
      },
    };
    const store = createPlatformSecureRevocationFloorStore(backend);

    expect(await store.getMinRevocationVersion("acct-1")).toBe(0);
    await store.setMinRevocationVersion("acct-1", 4);
    expect(await store.getMinRevocationVersion("acct-1")).toBe(4);

    // Lower version must never roll back the persisted floor
    await store.setMinRevocationVersion("acct-1", 2);
    expect(await store.getMinRevocationVersion("acct-1")).toBe(4);

    await store.setMinRevocationVersion("acct-1", 7);
    expect(await store.getMinRevocationVersion("acct-1")).toBe(7);

    // Org floor is tracked independently
    expect(await store.getMinOrgRevocationVersion("org-acme")).toBe(0);
    await store.setMinOrgRevocationVersion("org-acme", 3);
    await store.setMinOrgRevocationVersion("org-acme", 1);
    expect(await store.getMinOrgRevocationVersion("org-acme")).toBe(3);

    // Corrupted persisted value fails closed
    map.set("waylode.srl.min_version.acct-1", "corrupted");
    await expect(store.getMinRevocationVersion("acct-1")).rejects.toThrow(
      /Corrupted persisted revocation floor/i,
    );
  });

  it("fails closed when default platform secure storage is unavailable", async () => {
    const store = createPlatformSecureRevocationFloorStore();
    await expect(store.getMinRevocationVersion("acct-1")).rejects.toThrow(
      /expo-secure-store/i,
    );
  });
});

describe("noiseRelayTransport fail-closed SRL rollback & Org-SRL enforcement", () => {
  function setupTransportTest(opts: {
    floorStore: InMemoryRevocationFloorStore;
    accountSrl: SignedRevocationList;
    orgSrl?: OrgSignedRevocationList;
    orgPolicy?: { orgId: string; orgPubEd25519B64: string } | null;
    verifyOrgRevocationList?: (params: {
      org_revocations_json: string;
      expected_org_id: string;
      org_pub_ed25519_b64: string;
      min_org_revocation_version: number;
      now_sec: number;
    }) => Promise<number>;
  }) {
    let rawSocket: RawCarrierSocketLike | null = null;
    const rawSent: string[] = [];
    const closeEvents: Array<{ code: number; reason?: string }> = [];
    const errors: unknown[] = [];
    const capturedInitParams: Array<{ min_revocation_version: number; now_sec: number }> = [];

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      now: () => NOW_MS,
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 2,
      getAccountId: () => "acct-alice",
      getOrgPolicy: () => opts.orgPolicy ?? null,
      revocationFloorStore: opts.floorStore,
      getPairedHost: () => ({
        hostId: "mac-host-1",
        accountId: "acct-alice",
        remoteCertJson: '{"version":2,"device_id":"mac-host-1"}',
      }),
      fetchImpl: async (url) => {
        if (url.includes("/v1/org/")) {
          return {
            ok: Boolean(opts.orgSrl),
            status: opts.orgSrl ? 200 : 404,
            async json() {
              return opts.orgSrl ?? { error: "not_found" };
            },
          };
        }
        return {
          ok: true,
          status: 200,
          async json() {
            return opts.accountSrl;
          },
        };
      },
      createRawSocket: () => {
        const sock: RawCarrierSocketLike = {
          send(data) {
            rawSent.push(data);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        rawSocket = sock;
        return sock;
      },
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-1",
            "X-GitPulse-Timestamp": String(NOW_MS),
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew(params) {
          capturedInitParams.push({
            min_revocation_version: params.min_revocation_version,
            now_sec: params.now_sec,
          });
          return {
            session_id: "sess-1",
            handshake_init_b64: "initB64==",
          };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_s, pt) {
          return `enc(${pt})`;
        },
        async tunnelDecrypt(_s, ct) {
          return ct;
        },
        async tunnelClose() {},
        verifyOrgRevocationList: opts.verifyOrgRevocationList,
      },
    });

    const tunnel = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    tunnel.onclose = (ev) => closeEvents.push(ev);
    tunnel.onerror = (err) => errors.push(err);

    return {
      openRaw: async () => {
        await new Promise((r) => setTimeout(r, 15));
        rawSocket?.onopen?.();
        await new Promise((r) => setTimeout(r, 20));
      },
      rawSent,
      closeEvents,
      errors,
      capturedInitParams,
    };
  }

  it("passes persisted min_revocation_version floor (not server version) to tunnelInitiatorNew and advances floor", async () => {
    const floorStore = new InMemoryRevocationFloorStore();
    await floorStore.setMinRevocationVersion("acct-alice", 3);

    const h = setupTransportTest({
      floorStore,
      accountSrl: makeAccountSrl({ version: 5 }),
    });
    await h.openRaw();

    expect(h.errors).toHaveLength(0);
    expect(h.capturedInitParams).toEqual([
      { min_revocation_version: 3, now_sec: NOW_SEC },
    ]);
    expect(h.rawSent).toHaveLength(1);
    expect(await floorStore.getMinRevocationVersion("acct-alice")).toBe(5);
  });

  it("aborts Noise IK handshake when relay replays a rolled-back SRL (version < persisted floor)", async () => {
    const floorStore = new InMemoryRevocationFloorStore();
    await floorStore.setMinRevocationVersion("acct-alice", 6);

    const h = setupTransportTest({
      floorStore,
      accountSrl: makeAccountSrl({ version: 5 }),
    });
    await h.openRaw();

    expect(h.capturedInitParams).toHaveLength(0);
    expect(h.rawSent).toHaveLength(0);
    expect(h.closeEvents[0]?.reason).toBe("noise_ik_handshake_failed");
    expect(String(h.errors[0])).toMatch(/rollback/i);
    expect(await floorStore.getMinRevocationVersion("acct-alice")).toBe(6);
  });

  it("aborts Noise IK handshake when SRL is expired", async () => {
    const floorStore = new InMemoryRevocationFloorStore();
    const h = setupTransportTest({
      floorStore,
      accountSrl: makeAccountSrl({ expires_at: NOW_SEC - 1 }),
    });
    await h.openRaw();

    expect(h.capturedInitParams).toHaveLength(0);
    expect(h.rawSent).toHaveLength(0);
    expect(String(h.errors[0])).toMatch(/expired/i);
  });

  it("enforces enterprise Org-SRL during handshake and blocks org-revoked host even when Account-SRL is unchanged", async () => {
    const floorStore = new InMemoryRevocationFloorStore();
    await floorStore.setMinOrgRevocationVersion("org-acme", 2);

    const h = setupTransportTest({
      floorStore,
      accountSrl: makeAccountSrl({ version: 5, revoked_device_ids: [] }),
      orgPolicy: {
        orgId: "org-acme",
        orgPubEd25519B64: "pinnedOrgPubEd25519==",
      },
      orgSrl: makeOrgSrl({
        version: 4,
        revoked_device_ids: ["mac-host-1"],
      }),
      verifyOrgRevocationList: async (params) => {
        expect(params.expected_org_id).toBe("org-acme");
        expect(params.org_pub_ed25519_b64).toBe("pinnedOrgPubEd25519==");
        expect(params.min_org_revocation_version).toBe(2);
        return 4;
      },
    });
    await h.openRaw();

    expect(h.capturedInitParams).toHaveLength(0);
    expect(h.rawSent).toHaveLength(0);
    expect(String(h.errors[0])).toMatch(/revoked by organization/i);
  });
});

describe("ControlPlaneClient pushed SRL & Org-SRL verification", () => {
  function makeClient(opts: {
    floorStore: InMemoryRevocationFloorStore;
    identityPubEd25519B64?: string;
    orgPolicy?: { orgId: string; orgPubEd25519B64: string } | null;
    verifyRevocationList?: (params: {
      revocations_json: string;
      identity_pub_ed25519_b64: string;
      min_revocation_version: number;
      now_sec: number;
    }) => Promise<number>;
    verifyOrgRevocationList?: (params: {
      org_revocations_json: string;
      expected_org_id: string;
      org_pub_ed25519_b64: string;
      min_org_revocation_version: number;
      now_sec: number;
    }) => Promise<number>;
  }) {
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      accountId: "acct-alice",
      identityPubEd25519B64: opts.identityPubEd25519B64 ?? "pinnedIdentityPub==",
      orgPolicy: opts.orgPolicy ?? null,
      revocationFloorStore: opts.floorStore,
      now: () => NOW_MS,
      crypto: {
        verifyRevocationList: opts.verifyRevocationList,
        verifyOrgRevocationList: opts.verifyOrgRevocationList,
      },
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted(): EncryptedTunnelSocket {
          return {
            sendEncryptedEvent() {},
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
        },
      },
    });

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
      paired_devices: [
        {
          device_id: "mac-host-1",
          name: "Mac Studio",
          kind: "desktop",
          hardware_backed: true,
          expires_at: NOW_SEC + 86400,
          revoked: false,
        },
      ],
    });

    return client;
  }

  it("rejects forged, expired, and rolled-back pushed revocation_list_update events", async () => {
    const floorStore = new InMemoryRevocationFloorStore();
    await floorStore.setMinRevocationVersion("acct-alice", 5);

    const client = makeClient({
      floorStore,
      verifyRevocationList: async (params) => {
        const parsed = JSON.parse(params.revocations_json) as SignedRevocationList;
        if (parsed.identity_sig_b64 !== "validIdentitySig==") {
          throw new Error("invalid Ed25519 signature");
        }
        return parsed.version;
      },
    });

    // 1. Forged signature rejected
    const forgedOk = await client.verifyAndApplyRevocationListUpdate(
      makeAccountSrl({
        version: 6,
        revoked_device_ids: ["ios-dev-1"],
        identity_sig_b64: "forgedSig==",
      }),
    );
    expect(forgedOk).toBe(false);
    expect(client.getState().connectionState).not.toBe("revoked");
    expect(await floorStore.getMinRevocationVersion("acct-alice")).toBe(5);
    expect(client.getState().banners[0]?.title).toBe("Revocation List Verification Failed");

    // 2. Expired SRL rejected
    const expiredOk = await client.verifyAndApplyRevocationListUpdate(
      makeAccountSrl({
        version: 7,
        expires_at: NOW_SEC - 10,
        revoked_device_ids: ["mac-host-1"],
      }),
    );
    expect(expiredOk).toBe(false);
    expect(client.getState().pairedDevices[0]?.revoked).toBe(false);
    expect(await floorStore.getMinRevocationVersion("acct-alice")).toBe(5);

    // 3. Rolled-back SRL (v4 < floor v5) rejected
    const rollbackOk = await client.verifyAndApplyRevocationListUpdate(
      makeAccountSrl({
        version: 4,
        revoked_device_ids: ["mac-host-1"],
      }),
    );
    expect(rollbackOk).toBe(false);
    expect(client.getState().pairedDevices[0]?.revoked).toBe(false);
    expect(await floorStore.getMinRevocationVersion("acct-alice")).toBe(5);

    // 4. Valid monotonic SRL (v6 >= v5) accepted and advances floor
    const validOk = await client.verifyAndApplyRevocationListUpdate(
      makeAccountSrl({
        version: 6,
        revoked_device_ids: ["mac-host-1"],
      }),
    );
    expect(validOk).toBe(true);
    expect(client.getState().pairedDevices[0]?.revoked).toBe(true);
    expect(await floorStore.getMinRevocationVersion("acct-alice")).toBe(6);
  });

  it("verifies enterprise org_revocation_list_update and evicts org-revoked device even when Account-SRL is unchanged", async () => {
    const floorStore = new InMemoryRevocationFloorStore();
    await floorStore.setMinOrgRevocationVersion("org-acme", 2);

    const client = makeClient({
      floorStore,
      orgPolicy: {
        orgId: "org-acme",
        orgPubEd25519B64: "pinnedOrgPubEd25519==",
      },
      verifyOrgRevocationList: async (params) => {
        const parsed = JSON.parse(params.org_revocations_json) as OrgSignedRevocationList;
        if (parsed.org_sig_b64 !== "validOrgSig==") {
          throw new Error("invalid org Ed25519 signature");
        }
        return parsed.version;
      },
    });

    // Forged org SRL rejected
    const forgedOrgOk = await client.verifyAndApplyOrgRevocationListUpdate(
      makeOrgSrl({
        version: 3,
        revoked_device_ids: ["ios-dev-1"],
        org_sig_b64: "badOrgSig==",
      }),
    );
    expect(forgedOrgOk).toBe(false);
    expect(client.getState().connectionState).not.toBe("revoked");

    // Valid org SRL evicts local device org-wide and advances org floor
    const validOrgOk = await client.verifyAndApplyOrgRevocationListUpdate(
      makeOrgSrl({
        version: 4,
        revoked_device_ids: ["ios-dev-1"],
      }),
    );
    expect(validOrgOk).toBe(true);
    expect(client.getState().connectionState).toBe("revoked");
    expect(await floorStore.getMinOrgRevocationVersion("org-acme")).toBe(4);
  });
});
