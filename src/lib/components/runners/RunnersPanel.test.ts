import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import BringBackReview from "./BringBackReview.svelte";
import RunnersPanel from "./RunnersPanel.svelte";
import type { SnapshotReview } from "../../runners/client";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "RunnersPanel.svelte"), "utf8");
const bringBackSource = readFileSync(join(here, "BringBackReview.svelte"), "utf8");

describe("RunnersPanel", () => {
  it("renders zero-sign-in Primary SSH Runners and BYOK Cloud VMs controls", () => {
    const { body } = render(RunnersPanel, { props: { active: false } });
    expect(body).toContain('data-testid="runners-panel"');
    expect(body).toContain("Your own hosts and your own AWS account. No Waylode account, no relay; host keys are pinned.");
    expect(body).not.toContain("zero sign-in");
    expect(body).toContain('data-testid="runner-alias-input"');
    expect(body).toContain('data-testid="runner-hostkey-input"');
    expect(body).toContain("no TOFU");
    expect(body).toContain('data-testid="cloud-profile-input"');
    expect(body).toContain('data-testid="provision-create-btn"');
  });

  it("wires only safe permission modes (inspect/ask/edit) and all runner lifecycle actions", () => {
    expect(source).toContain("RUNNER_PERMISSION_MODES");
    expect(source).not.toContain('"bypass"');
    expect(source).toContain("addRunner");
    expect(source).toContain("probeRunner");
    expect(source).toContain("removeRunner");
    expect(source).toContain("startRunnerSession");
    expect(source).toContain("reconnectRunnerSession");
    expect(source).toContain("stopRunnerSession");
    expect(source).toContain("bringBackRunnerSession");
    expect(source).toContain("getRunnerQuarantineReview");
    expect(source).toContain("cleanupRunnerSession");
    expect(source).toContain("saveCloudVmsConfig");
    expect(source).toContain("createProvisionedVm");
    expect(source).toContain("teardownProvisionedVm");
  });

  it("reads approvals after the rest of the panel, and takes the hourly estimate from a number input", () => {
    // The approvals read asks ssh about each approved host; it must not hold the first render.
    const refresh = source.slice(source.indexOf("async function refreshAll"), source.indexOf("async function refreshApprovals"));
    expect(refresh).not.toContain("listRunnerApprovals()");
    expect(refresh).toContain("refreshApprovals()");
    // `<input type="number">` binds a number, or null once cleared: never call string methods on it.
    expect(source).toContain("parseHourlyEstimateCents(vmHourlyCents)");
    expect(source).not.toContain("vmHourlyCents.trim()");
  });

  it("exposes a Review button on brought-back sessions and wires BringBackReview to DiffViewer and Land controls", () => {
    expect(source).toContain("session.brought_back");
    expect(source).toContain('data-testid="runner-session-review-btn"');
    expect(source).toContain("handleReviewQuarantine(session.id)");

    expect(bringBackSource).toContain("repoStore.selectCompareDiff(review.merge_base, review.manifest.tip_oid)");
    expect(bringBackSource).toContain("repoStore.selectCompareFileDiff(review.merge_base, review.manifest.tip_oid, path)");
    expect(bringBackSource).toContain('interfaceStore.setGlobalSurface("repository")');
    expect(bringBackSource).toContain("landRunnerQuarantine");

    const sampleReview: SnapshotReview = {
      id: "review-1",
      lane: "runners/box/0123456789abcdef",
      quarantine_ref: "refs/gitpulse/quarantine/runners/box/0123456789abcdef",
      merge_base: "1111111111111111111111111111111111111111",
      manifest: {
        format_version: 1,
        source_repo_fingerprint: "root",
        lane: "runners/box/0123456789abcdef",
        base_oid: "1111111111111111111111111111111111111111",
        tip_oid: "2222222222222222222222222222222222222222",
        created_at: "2026-12-13T00:00:00Z",
        files_changed: 600,
      },
      files: [{ path: "src/app.ts", status: "M", old_mode: "100644", new_mode: "100644" }],
      files_total: 600,
      files_truncated: true,
    };

    const { body } = render(BringBackReview, {
      props: { review: sampleReview, sessionId: "0123456789abcdef" },
    });
    expect(body).toContain('data-testid="runner-bringback-open-diff"');
    expect(body).toContain('data-testid="runner-land-mode"');
    expect(body).toContain('data-testid="runner-land-btn"');
    expect(body).toContain('data-testid="runner-bringback-file-btn"');
    expect(body).toContain("Open the full diff in DiffViewer to inspect all changes.");
    expect(body).not.toContain("git diff ");
  });
});
