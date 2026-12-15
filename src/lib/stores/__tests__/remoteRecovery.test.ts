import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import { IpcError } from "../../ipc/invoke";
import { memoryStorage } from "../../repos/persist";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { toastStore } from "../toastStore";
import {
  isRemoteCancelledError,
  isRemoteFailureError,
  parseRemoteRecoveryState,
  redactRemoteStderr,
  remoteRecoveryStore,
  verificationCommandFor,
} from "../remoteRecoveryStore";
import RemoteRecoveryDrawer from "../../components/RemoteRecoveryDrawer.svelte";

const drawerSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "..", "..", "components", "RemoteRecoveryDrawer.svelte"),
  "utf8",
);

function makeStore(overrides: Record<string, (args?: Record<string, unknown>) => unknown> = {}) {
  const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
  const invoke: InvokeFn = async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd in overrides) {
      return overrides[cmd](args) as never;
    }
    switch (cmd) {
      case "cmd_resolve_repo":
        return { path: String(args?.repoPath), name: "demo", is_bare: false } as never;
      case "cmd_list_branches":
        return [] as never;
      case "cmd_get_status":
        return [] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_repo_operation":
        return null as never;
      case "cmd_watch_repo":
        return String(args?.repoPath) as never;
      case "cmd_unwatch_repo":
      case "cmd_note_tab_activated":
      case "cmd_set_recent_menu":
        return undefined as never;
      default:
        throw new Error(`unexpected command ${cmd}`);
    }
  };
  const store = createRepoStore({
    invoke,
    storage: memoryStorage(),
    caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
  });
  return { store, calls };
}

afterEach(() => {
  remoteRecoveryStore.close();
  toastStore.clear();
});

describe("remoteRecoveryStore helpers", () => {
  it("recognizes all five remote IpcErrorKind values", () => {
    for (const kind of [
      "remote_auth_failed",
      "remote_host_key_untrusted",
      "remote_non_fast_forward",
      "remote_unreachable",
      "remote_cancelled",
    ] as const) {
      expect(isRemoteFailureError(new IpcError(kind, "msg"))).toBe(true);
    }
    expect(isRemoteFailureError(new IpcError("unclassified", "msg"))).toBe(false);
    expect(isRemoteCancelledError(new IpcError("remote_cancelled", "msg"))).toBe(true);
    expect(isRemoteCancelledError(new IpcError("remote_auth_failed", "msg"))).toBe(false);
  });

  it("redacts embedded credentials and sanitizes hostnames in verification commands", () => {
    expect(
      redactRemoteStderr("fatal: Authentication failed for 'https://alice:ghp_secret123@github.com/org/repo.git'"),
    ).toBe("fatal: Authentication failed for 'https://***@github.com/org/repo.git'");

    const hostKeyState = parseRemoteRecoveryState(
      new IpcError("remote_host_key_untrusted", "Host key verification failed.", {
        operation: "pull",
        remote: "origin",
        branch: "main",
        host: "git.corp.internal",
        transport: "ssh",
        can_force_with_lease: false,
      }),
      { operation: "pull", target: null },
    );
    expect(hostKeyState).not.toBeNull();
    expect(verificationCommandFor(hostKeyState!)).toBe("ssh-keyscan -H git.corp.internal");

    const sshAuthState = parseRemoteRecoveryState(
      new IpcError("remote_auth_failed", "Permission denied (publickey).", {
        operation: "fetch",
        remote: "origin",
        branch: null,
        host: "github.com",
        transport: "ssh",
        can_force_with_lease: false,
      }),
      { operation: "fetch", target: null },
    );
    expect(verificationCommandFor(sshAuthState!)).toBe("ssh -T git@github.com");

    // Hostname with shell metacharacters is rejected.
    const crafted = parseRemoteRecoveryState(
      new IpcError("remote_host_key_untrusted", "Host key verification failed.", {
        operation: "fetch",
        remote: "origin",
        branch: null,
        host: "evil.host;rm -rf /",
        transport: "ssh",
        can_force_with_lease: false,
      }),
      { operation: "fetch", target: null },
    );
    expect(crafted?.host).toBeNull();
    expect(verificationCommandFor(crafted!)).toBeNull();
  });
});

describe("repoStore remote recovery interception and cancel", () => {
  it("opens Remote Recovery Drawer on non-fast-forward push without setting generic error", async () => {
    const { store } = makeStore({
      cmd_push: () => {
        throw new IpcError(
          "remote_non_fast_forward",
          "! [rejected] feat/rebased -> feat/rebased (non-fast-forward)",
          {
            operation: "push",
            remote: "origin",
            branch: "feat/rebased",
            host: "github.com",
            transport: "ssh",
            can_force_with_lease: true,
          },
        );
      },
    });
    await store.openRepo("/r/demo");
    const outcome = await store.push("origin", "feat/rebased");
    expect(outcome.ok).toBe(false);
    expect(outcome.surfaced).toBe(true);
    expect(get(store).error).toBeNull();

    const recovery = get(remoteRecoveryStore);
    expect(recovery).not.toBeNull();
    expect(recovery?.kind).toBe("remote_non_fast_forward");
    expect(recovery?.canForceWithLease).toBe(true);
    expect(recovery?.branch).toBe("feat/rebased");
  });

  it("opens Remote Recovery Drawer on host-key and auth failures for pull and fetch", async () => {
    const { store } = makeStore({
      cmd_pull: () => {
        throw new IpcError("remote_host_key_untrusted", "Host key verification failed.", {
          operation: "pull",
          remote: "origin",
          branch: "main",
          host: "git.corp.internal",
          transport: "ssh",
          can_force_with_lease: false,
        });
      },
      cmd_fetch: () => {
        throw new IpcError("remote_unreachable", "Could not resolve host: git.corp.internal", {
          operation: "fetch",
          remote: "origin",
          branch: null,
          host: "git.corp.internal",
          transport: "https",
          can_force_with_lease: false,
        });
      },
    });
    await store.openRepo("/r/demo");

    await store.pull("origin", "main");
    expect(get(remoteRecoveryStore)?.kind).toBe("remote_host_key_untrusted");
    expect(get(remoteRecoveryStore)?.host).toBe("git.corp.internal");

    await store.fetch("origin");
    expect(get(remoteRecoveryStore)?.kind).toBe("remote_unreachable");
    expect(get(store).error).toBeNull();
  });

  it("surfaces remote_cancelled as a clean info toast instead of opening the recovery drawer", async () => {
    const { store } = makeStore({
      cmd_fetch: () => {
        throw new IpcError("remote_cancelled", "git fetch was cancelled.", {
          operation: "fetch",
          remote: "origin",
          branch: null,
          host: "github.com",
          transport: "ssh",
          can_force_with_lease: false,
        });
      },
    });
    await store.openRepo("/r/demo");

    const outcome = await store.fetch("origin");
    expect(outcome.ok).toBe(false);
    expect(outcome.surfaced).toBe(true);
    expect(get(remoteRecoveryStore)).toBeNull();
    expect(get(toastStore).some((t) => t.kind === "info" && t.message === "Fetch cancelled.")).toBe(true);
  });

  it("invokes cmd_cancel_remote_op for the active repository", async () => {
    const { store, calls } = makeStore({
      cmd_cancel_remote_op: () => 1,
    });
    await store.openRepo("/r/demo");
    const stopped = await store.cancelRemoteOp();
    expect(stopped).toBe(1);
    expect(calls).toContainEqual({
      cmd: "cmd_cancel_remote_op",
      args: { repoPath: "/r/demo" },
    });
  });
});

describe("RemoteRecoveryDrawer rendering and recovery wiring", () => {
  it("renders Pull (Rebase), Pull (Merge), Force push with lease, and Raw error output for non-fast-forward", () => {
    remoteRecoveryStore.open({
      kind: "remote_non_fast_forward",
      operation: "push",
      remote: "origin",
      branch: "feat/rebased",
      host: "github.com",
      transport: "ssh",
      canForceWithLease: true,
      rawStderr: "! [rejected] feat/rebased -> feat/rebased (non-fast-forward)",
      target: { tabId: "t1", path: "/r/demo" },
    });

    const html = render(RemoteRecoveryDrawer).body;
    expect(html).toContain("Pull (Rebase)");
    expect(html).toContain("Pull (Merge)");
    expect(html).toContain("Force push with lease");
    expect(html).toContain("Raw error output");
    expect(html).toContain("feat/rebased");
    // Ensure force-with-lease routes through repoStore.push(..., true, s.target)
    expect(drawerSource).toContain("repoStore.push(s.remote ?? undefined, s.branch ?? undefined, true, s.target)");
  });

  it("renders verification command, Copy verification command, and Retry for SSH host key failures", () => {
    remoteRecoveryStore.open({
      kind: "remote_host_key_untrusted",
      operation: "pull",
      remote: "origin",
      branch: "main",
      host: "git.corp.internal",
      transport: "ssh",
      canForceWithLease: false,
      rawStderr: "Host key verification failed.",
      target: { tabId: "t1", path: "/r/demo" },
    });

    const html = render(RemoteRecoveryDrawer).body;
    expect(html).toContain("ssh-keyscan -H git.corp.internal");
    expect(html).toContain("Copy verification command");
    expect(html).toContain("Retry");
    expect(html).not.toContain("Force push with lease");
  });
});
