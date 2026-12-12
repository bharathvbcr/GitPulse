import { describe, expect, it, vi } from "vitest";
import { ControlPlaneClient } from "../src/client/ControlPlaneClient";

interface HookSlot {
  value: unknown;
}

/**
 * Minimal deterministic React hook runtime to exercise `ControlPlaneProvider` lifecycle
 * in Vitest's Node environment without requiring react-dom.
 */
function createHookTestHarness() {
  const slots: HookSlot[] = [];
  const effects: Array<{
    deps: readonly unknown[] | undefined;
    fn: () => void | (() => void);
    cleanup?: () => void;
  }> = [];
  let cursor = 0;
  let effectCursor = 0;
  let renderFn: (() => unknown) | null = null;
  const setStateCalls: Array<unknown> = [];

  const flushEffects = () => {
    for (const eff of effects) {
      if (eff.cleanup) {
        eff.cleanup();
        eff.cleanup = undefined;
      }
    }
    // Re-run only newly registered or changed effects via runPendingEffects
  };

  const pendingEffects: Array<{ idx: number; fn: () => void | (() => void) }> = [];

  const reactMock = {
    createContext: <T,>(defaultValue: T) => ({
      Provider: ({ value, children }: { value: T; children: unknown }) => ({ value, children }),
      _currentValue: defaultValue,
    }),
    useContext: () => null,
    useRef: <T,>(initial: T) => {
      const idx = cursor++;
      if (!slots[idx]) {
        slots[idx] = { value: { current: initial } };
      }
      return slots[idx]!.value as { current: T };
    },
    useState: <T,>(initial: T | (() => T)): [T, (next: T | ((prev: T) => T)) => void] => {
      const idx = cursor++;
      if (!slots[idx]) {
        const val = typeof initial === "function" ? (initial as () => T)() : initial;
        slots[idx] = { value: val };
      }
      const setter = (next: T | ((prev: T) => T)) => {
        const prev = slots[idx]!.value as T;
        const resolved = typeof next === "function" ? (next as (p: T) => T)(prev) : next;
        slots[idx]!.value = resolved;
        setStateCalls.push(resolved);
      };
      return [slots[idx]!.value as T, setter];
    },
    useMemo: <T,>(factory: () => T, deps: readonly unknown[]) => {
      const idx = cursor++;
      const existing = slots[idx]?.value as { value: T; deps: readonly unknown[] } | undefined;
      const changed =
        !existing ||
        existing.deps.length !== deps.length ||
        deps.some((d, i) => !Object.is(d, existing.deps[i]));
      if (changed) {
        const value = factory();
        slots[idx] = { value: { value, deps } };
        return value;
      }
      return existing.value;
    },
    // The provider memoizes handlers with useCallback; same slot rule as useMemo.
    useCallback: <T,>(callback: T, deps: readonly unknown[]): T => {
      const idx = cursor++;
      const existing = slots[idx]?.value as { value: T; deps: readonly unknown[] } | undefined;
      const changed =
        !existing ||
        existing.deps.length !== deps.length ||
        deps.some((d, i) => !Object.is(d, existing.deps[i]));
      if (changed) {
        slots[idx] = { value: { value: callback, deps } };
        return callback;
      }
      return existing.value;
    },
    useEffect: (fn: () => void | (() => void), deps?: readonly unknown[]) => {
      const idx = effectCursor++;
      const existing = effects[idx];
      const changed =
        !existing ||
        !deps ||
        !existing.deps ||
        existing.deps.length !== deps.length ||
        deps.some((d, i) => !Object.is(d, existing.deps![i]));
      if (changed) {
        pendingEffects.push({ idx, fn });
        effects[idx] = { deps, fn, cleanup: existing?.cleanup };
      }
    },
  };

  const render = (fn: () => unknown) => {
    renderFn = fn;
    cursor = 0;
    effectCursor = 0;
    pendingEffects.length = 0;
    const out = fn();
    for (const item of pendingEffects) {
      const slot = effects[item.idx]!;
      slot.cleanup?.();
      const cleanup = item.fn();
      slot.cleanup = typeof cleanup === "function" ? cleanup : undefined;
    }
    return out;
  };

  const rerender = () => {
    if (!renderFn) throw new Error("Must call render() first");
    return render(renderFn);
  };

  const unmount = () => {
    flushEffects();
  };

  return { reactMock, render, rerender, unmount, setStateCalls };
}

const harness = createHookTestHarness();

let resolveDeviceKeys!: (keys: {
  device_id: string;
  ed25519_pub_b64: string;
  x25519_pub_b64: string;
  approval_pub_p256_b64: string;
  hardware_backed: boolean;
  key_storage_backend: "ios_secure_enclave";
}) => void;

vi.mock("react", () => harness.reactMock);
vi.mock("@waylode/crypto", () => ({
  WaylodeCrypto: {
    ensureDeviceKeys: () =>
      new Promise((resolve) => {
        resolveDeviceKeys = resolve;
      }),
    presentApprovalSheet: vi.fn(),
    presentSteeringConfirmSheet: vi.fn(),
    signDenyWithoutApprove: vi.fn(),
  },
}));

describe("ControlPlaneProvider lifecycle", () => {
  it("disconnects prior ControlPlaneClient and syncs state immediately when deviceKeys resolves", async () => {
    const disconnectSpy = vi.spyOn(ControlPlaneClient.prototype, "disconnect");
    const { ControlPlaneProvider } = await import("../src/state/ControlPlaneContext");

    const firstRender = harness.render(() =>
      ControlPlaneProvider({
        relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        children: null,
      }),
    ) as { props: { value: { client: ControlPlaneClient } } };

    const firstClient = firstRender.props.value.client;
    expect(firstClient).toBeInstanceOf(ControlPlaneClient);
    expect(disconnectSpy).not.toHaveBeenCalled();

    // Simulate firstClient receiving state before deviceKeys resolves
    firstClient.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 9,
      seq: 42,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
    });

    // Resolve deviceKeys -> triggers ControlPlaneClient recreation on re-render
    resolveDeviceKeys({
      device_id: "ios-real-device-99",
      ed25519_pub_b64: "edPub==",
      x25519_pub_b64: "xPub==",
      approval_pub_p256_b64: "p256Pub==",
      hardware_backed: true,
      key_storage_backend: "ios_secure_enclave",
    });
    await Promise.resolve();
    await Promise.resolve();

    const secondRender = harness.rerender() as {
      props: { value: { client: ControlPlaneClient } };
    };
    const secondClient = secondRender.props.value.client;

    expect(secondClient).not.toBe(firstClient);
    expect(disconnectSpy).toHaveBeenCalledTimes(1);
    expect(disconnectSpy.mock.instances[0]).toBe(firstClient);

    // State was immediately synced to the recreated client's initial state (epoch 0, seq 0)
    const thirdRender = harness.rerender() as {
      props: { value: { state: { hostEpoch: number; lastSeq: number } } };
    };
    expect(thirdRender.props.value.state.hostEpoch).toBe(0);
    expect(thirdRender.props.value.state.lastSeq).toBe(0);

    // Unmount also disconnects the active client
    harness.unmount();
    expect(disconnectSpy).toHaveBeenCalledTimes(2);
    expect(disconnectSpy.mock.instances[1]).toBe(secondClient);
    disconnectSpy.mockRestore();
  });
});
