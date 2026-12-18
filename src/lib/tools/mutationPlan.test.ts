import { describe, expect, it, vi } from "vitest";
import { IpcError } from "../ipc/invoke";
import {
  confirmAndRunMutationPlan,
  formatMutationPlanMessage,
  type MutationPlan,
} from "./mutationPlan";
import { confirmAndInstallExternalTool } from "./externalTools";
import { confirmAndInitializeDevcouncil } from "../codeintel/client";

function samplePlan(plan_id: string, summary = "Install devmap"): MutationPlan {
  return {
    plan_id,
    expires_at: "2026-12-18T00:00:00Z",
    summary,
    targets: [
      {
        path: "/Users/test/.cargo/bin/devmap",
        action: "install_binary",
        command: "cargo install --git https://example.invalid devmap-cli",
        detail: "Install devmap via toolchain",
      },
      {
        path: "/Users/test/.config/waylode/tools.json",
        action: "write_config",
        detail: "Record installed devmap binary path",
      },
    ],
    requires_mutation: true,
  };
}

describe("formatMutationPlanMessage", () => {
  it("lists summary, every target path, action label, detail, and command", () => {
    const text = formatMutationPlanMessage(samplePlan("tok-1"));
    expect(text).toContain("Install devmap");
    expect(text).toContain("Install binary: /Users/test/.cargo/bin/devmap");
    expect(text).toContain("Command: cargo install --git https://example.invalid devmap-cli");
    expect(text).toContain("Update config: /Users/test/.config/waylode/tools.json");
    expect(text).toContain("Record installed devmap binary path");
  });

  it("prepends refresh notice when retrying after an expired token", () => {
    const text = formatMutationPlanMessage(
      samplePlan("tok-2"),
      "The preview plan expired before confirmation.",
    );
    expect(text.startsWith("The preview plan expired before confirmation.")).toBe(true);
  });
});

describe("confirmAndRunMutationPlan", () => {
  it("cancels without executing when askConfirm is declined", async () => {
    const fetchPlan = vi.fn(async () => samplePlan("tok-cancel"));
    const execute = vi.fn(async () => "ran");
    const askConfirm = vi.fn(async () => false);

    const outcome = await confirmAndRunMutationPlan({
      title: "Install devmap?",
      fetchPlan,
      execute,
      askConfirm,
    });

    expect(outcome.status).toBe("cancelled");
    expect(fetchPlan).toHaveBeenCalledTimes(1);
    expect(askConfirm).toHaveBeenCalledTimes(1);
    expect(execute).not.toHaveBeenCalled();
  });

  it("submits the previewed plan_id on approval", async () => {
    const fetchPlan = vi.fn(async () => samplePlan("tok-ok"));
    const execute = vi.fn(async (planId: string) => `done:${planId}`);
    const askConfirm = vi.fn(async () => true);

    const outcome = await confirmAndRunMutationPlan({
      title: "Install devmap?",
      confirmLabel: "Install",
      fetchPlan,
      execute,
      askConfirm,
    });

    expect(outcome.status).toBe("completed");
    if (outcome.status === "completed") {
      expect(outcome.result).toBe("done:tok-ok");
    }
    expect(execute).toHaveBeenCalledWith("tok-ok", expect.objectContaining({ plan_id: "tok-ok" }));
  });

  it("refreshes the preview and re-prompts when the backend rejects an expired token", async () => {
    const fetchPlan = vi
      .fn<() => Promise<MutationPlan>>()
      .mockResolvedValueOnce(samplePlan("tok-expired"))
      .mockResolvedValueOnce(samplePlan("tok-fresh"));
    const execute = vi
      .fn<(planId: string) => Promise<string>>()
      .mockRejectedValueOnce(
        new IpcError(
          "mutation_plan_invalid",
          "The preview plan expired before confirmation.",
          { reason: "expired" },
        ),
      )
      .mockResolvedValueOnce("ok-after-refresh");
    const askConfirm = vi.fn(async () => true);

    const outcome = await confirmAndRunMutationPlan({
      title: "Install devmap?",
      fetchPlan,
      execute,
      askConfirm,
    });

    expect(outcome.status).toBe("completed");
    if (outcome.status === "completed") {
      expect(outcome.result).toBe("ok-after-refresh");
    }
    expect(fetchPlan).toHaveBeenCalledTimes(2);
    expect(askConfirm).toHaveBeenCalledTimes(2);
    expect(askConfirm.mock.calls[1]?.[0].message).toContain(
      "The preview plan expired before confirmation.",
    );
    expect(execute).toHaveBeenNthCalledWith(1, "tok-expired", expect.any(Object));
    expect(execute).toHaveBeenNthCalledWith(2, "tok-fresh", expect.any(Object));
  });

  it("stops cleanly if the user cancels the refreshed confirmation after expiry", async () => {
    const fetchPlan = vi
      .fn<() => Promise<MutationPlan>>()
      .mockResolvedValueOnce(samplePlan("tok-expired"))
      .mockResolvedValueOnce(samplePlan("tok-fresh"));
    const execute = vi.fn().mockRejectedValueOnce(
      new IpcError("mutation_plan_invalid", "Expired.", { reason: "expired" }),
    );
    const askConfirm = vi
      .fn()
      .mockResolvedValueOnce(true)
      .mockResolvedValueOnce(false);

    const outcome = await confirmAndRunMutationPlan({
      title: "Install devmap?",
      fetchPlan,
      execute,
      askConfirm,
    });

    expect(outcome.status).toBe("cancelled");
    expect(execute).toHaveBeenCalledTimes(1);
    expect(askConfirm).toHaveBeenCalledTimes(2);
  });
});

describe("confirmAndInstallExternalTool & confirmAndInitializeDevcouncil", () => {
  it("confirmAndInstallExternalTool returns cancelled outcome without invoking install when declined", async () => {
    const preview = vi.fn(async () => samplePlan("tok-inst"));
    const install = vi.fn();
    const askConfirm = vi.fn(async () => false);

    const result = await confirmAndInstallExternalTool("devmap", "toolchain_remote", "devmap", {
      preview,
      install,
      askConfirm,
    });

    expect(result.ok).toBe(false);
    expect(result.cancelled).toBe(true);
    expect(install).not.toHaveBeenCalled();
  });

  it("confirmAndInitializeDevcouncil refreshes on expired token and submits fresh plan_id", async () => {
    const excludePlan = (id: string): MutationPlan => ({
      plan_id: id,
      expires_at: "2026-12-18T00:00:00Z",
      summary: "Append `/.devmap/` to local Git exclude",
      targets: [
        {
          path: "/repo/.git/info/exclude",
          action: "append_line",
          detail: "Append `/.devmap/`",
        },
      ],
      requires_mutation: true,
    });

    const preview = vi
      .fn()
      .mockResolvedValueOnce(excludePlan("ex-old"))
      .mockResolvedValueOnce(excludePlan("ex-new"));
    const initialize = vi
      .fn()
      .mockRejectedValueOnce(
        new IpcError("mutation_plan_invalid", "Expired token", { reason: "expired" }),
      )
      .mockResolvedValueOnce({
        repo: "/repo",
        state_dir: "/repo/.devmap",
        exclude: { status: "added", file: "/repo/.git/info/exclude", pattern: "/.devmap/" },
        workspace_registry: null,
        workspace_reason: null,
        skipped_untrusted: [],
        skipped_unavailable: [],
        devmap_available: true,
      });
    const askConfirm = vi.fn(async () => true);

    const report = await confirmAndInitializeDevcouncil("/repo", ["/repo"], {
      preview,
      initialize,
      askConfirm,
    });

    expect(report?.exclude.status).toBe("added");
    expect(initialize).toHaveBeenNthCalledWith(1, "/repo", ["/repo"], "ex-old");
    expect(initialize).toHaveBeenNthCalledWith(2, "/repo", ["/repo"], "ex-new");
  });
});
