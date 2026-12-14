import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RunnerProbeFindings from "./RunnerProbeFindings.svelte";
import UngatedChip from "./UngatedChip.svelte";
import BringBackReview from "./BringBackReview.svelte";
import RunnerApprovals from "./RunnerApprovals.svelte";
import type { ApprovalList, ApprovalView, RunnerBringBackReview } from "../../runners/client";

const noop = () => {};
const handlers = {
  onGrant: noop,
  onRevoke: noop,
  onToggleSignin: noop,
  onSaveToken: noop,
  onRemoveToken: noop,
};

function approval(extra: Partial<ApprovalView> = {}): ApprovalView {
  return {
    id: "a1",
    runner_id: "r1",
    runner_label: "devbox",
    tier: "host",
    remote_path: "/home/a",
    granted_at: "2026-11-01T00:00:00Z",
    last_used_at: "2026-11-02T00:00:00Z",
    expires_at: "2027-01-31T00:00:00Z",
    status: "valid",
    use_mac_signin: false,
    mac_signin_label: null,
    mac_signin_account: null,
    ...extra,
  };
}

function list(extra: Partial<ApprovalList> = {}): ApprovalList {
  return {
    approvals: [],
    ended: [],
    refused: 0,
    truncated: false,
    mac_signin_token_saved: false,
    signin_accounts: [],
    ...extra,
  };
}

describe("RunnerProbeFindings", () => {
  const checks = [
    { id: "git", status: "pass" as const, detail: "git 2.43", required: true },
    { id: "tmux", status: "fail" as const, detail: "tmux was not found", required: true },
    { id: "claude_signin", status: "fail" as const, detail: "Claude Code is not signed in", required: false },
    { id: "load", status: "not_run" as const, detail: "the probe did not report the load", required: false },
  ];

  it("lists every check that did not pass, blocking apart from advisory and not-run", () => {
    const { body } = render(RunnerProbeFindings, { props: { probe: { ready: false, checks } } });
    expect(body).toContain("tmux was not found");
    expect(body).toContain("Blocking");
    expect(body).toContain("Claude Code is not signed in");
    expect(body).toContain("Advisory");
    expect(body).toContain("Not checked");
    expect(body).not.toContain("git 2.43");
  });

  it("shows an advisory failure while the host is Ready", () => {
    const { body } = render(RunnerProbeFindings, {
      props: { probe: { ready: true, checks: checks.filter((c) => c.id !== "tmux") } },
    });
    expect(body).toContain("Claude Code is not signed in");
    expect(body).not.toContain("Blocking");
  });

  it("renders nothing when every check passed", () => {
    const { body } = render(RunnerProbeFindings, {
      props: { probe: { ready: true, checks: [checks[0]] } },
    });
    expect(body).not.toContain("runner-probe-findings");
  });
});

describe("UngatedChip", () => {
  it("uses the waylode-core badge word and says what it means", () => {
    const { body } = render(UngatedChip, { props: {} });
    expect(body).toContain("ungated");
    expect(body).toContain("command gate does not run on this host");
  });
});

describe("BringBackReview", () => {
  const review = (extra: Partial<RunnerBringBackReview>): RunnerBringBackReview => ({
    id: "s",
    lane: "l",
    quarantine_ref: "refs/gitpulse/quarantine-runner/s/l",
    manifest: {
      format_version: 1,
      source_repo_fingerprint: "f",
      lane: "l",
      base_oid: "b",
      tip_oid: "t",
      created_at: "now",
      files_changed: 600,
    },
    merge_base: "abc123",
    files: [{ path: "a.txt", status: "M", old_mode: "100644", new_mode: "100644" }],
    files_total: 600,
    files_truncated: false,
    diff: "diff --git a/a.txt b/a.txt\n@@ -1 +1 @@\n-old\n+new\n",
    diff_truncated: false,
    secrets: [],
    secrets_scan_incomplete: null,
    diverged: false,
    ...extra,
  });

  it("says the list is partial, with both numbers and how to see the rest", () => {
    const { body } = render(BringBackReview, { props: { review: review({ files_truncated: true }) } });
    expect(body).toContain("Showing first 1 of 600 files");
    expect(body).toContain("git diff abc123..refs/gitpulse/quarantine-runner/s/l");
  });

  it("says nothing of truncation for a complete list", () => {
    const { body } = render(BringBackReview, { props: { review: review({ files_truncated: false }) } });
    expect(body).not.toContain("Showing first");
  });

  it("renders unified diff, secret alerts, divergence warning, branch input, Accept and Discard", () => {
    const { body } = render(BringBackReview, {
      props: {
        repoPath: "/tmp/repo",
        review: review({
          id: "194a-deadbeef",
          lane: "runners/mini/sess-1",
          diverged: true,
          diff_truncated: true,
          secrets: [{ path: "secret.txt", line: 4, reason: "Possible secret or credential detected by dc_redact" }],
        }),
      },
    });
    expect(body).toContain('data-testid="runner-bringback-diverged"');
    expect(body).toContain("History rewritten");
    expect(body).toContain('data-testid="runner-bringback-secrets"');
    expect(body).toContain("secret.txt:4");
    expect(body).toContain('data-testid="runner-bringback-diff"');
    expect(body).toContain('data-testid="runner-bringback-diff-truncated"');
    expect(body).toContain('data-testid="runner-bringback-branch-input"');
    expect(body).toContain("runner/rebased-sess-1-deadbeef");
    expect(body).toContain('data-testid="runner-bringback-accept"');
    expect(body).toContain('data-testid="runner-bringback-discard"');
  });
});

describe("RunnerApprovals", () => {
  const runners = [] as never[];

  it("lists approvals with status, expiry and the sign-in switch and label", () => {
    const { body } = render(RunnerApprovals, {
      props: {
        list: list({
          approvals: [approval({ use_mac_signin: true, mac_signin_label: "uses your Mac's sign-in", status: "unverified" })],
        }),
        runners,
        ...handlers,
      },
    });
    expect(body).toContain("devbox");
    expect(body).toContain("unverified");
    expect(body).toContain("expires 2027-01-31T00:00:00Z");
    expect(body).toContain("uses your Mac's sign-in");
    expect(body).toContain('data-testid="approval-signin-switch"');
    expect(body).toMatch(/Use my Mac.{1,6}s Claude sign-in on this host/);
    expect(body).toContain("Revoke");
  });

  it("shows ended reasons and the truncated and refused counts instead of a clean list", () => {
    const { body } = render(RunnerApprovals, {
      props: {
        list: list({
          ended: [{ id: "e", runner_id: "r1", remote_path: "/srv", reason: "host_key_changed" }],
          refused: 2,
          truncated: true,
        }),
        runners,
        ...handlers,
      },
    });
    expect(body).toContain("the host's key changed");
    expect(body).toContain("2 entries in the approvals folder couldn't be used");
    expect(body).toContain("not every approval");
  });

  it("says approvals could not be read rather than showing none", () => {
    const { body } = render(RunnerApprovals, { props: { list: null, runners, ...handlers } });
    expect(body).toContain("couldn't be read");
    expect(body).not.toContain("No host or folder is approved yet");
  });

  it("has a password-type token field that never shows a value, and the saved state", () => {
    const yes = render(RunnerApprovals, {
      props: { list: list({ mac_signin_token_saved: true }), runners, ...handlers },
    }).body;
    expect(yes).toContain('type="password"');
    expect(yes).toContain("Saved in Keychain: yes");
    const unknown = render(RunnerApprovals, {
      props: { list: list({ mac_signin_token_saved: null }), runners, ...handlers },
    }).body;
    expect(unknown).toContain("Saved in Keychain: unknown");
  });

  it("lists named sign-in accounts with their saved state, never a token, and offers them per host", () => {
    const { body } = render(RunnerApprovals, {
      props: {
        list: list({
          approvals: [
            approval({
              use_mac_signin: true,
              mac_signin_account: "work",
              mac_signin_label: "uses your Mac's sign-in (work)",
            }),
          ],
          signin_accounts: [
            { name: "alt", saved: false },
            { name: "work", saved: true },
          ],
        }),
        runners,
        ...handlers,
      },
    });
    expect(body).toContain("uses your Mac's sign-in (work)");
    expect(body).toContain('data-testid="approval-signin-account"');
    expect(body).toMatch(/<option value="work"[^>]*selected/);
    expect(body.match(/data-testid="signin-account-row"/g)).toHaveLength(2);
    expect(body).toContain("Saved in Keychain: no");
    expect(body).toContain('data-testid="signin-token-account"');
    expect(body).not.toContain("test-token");
  });

  it("offers no per-host picker without named accounts, and says when they could not be listed", () => {
    const none = render(RunnerApprovals, {
      props: { list: list({ approvals: [approval()] }), runners, ...handlers },
    }).body;
    expect(none).not.toContain('data-testid="approval-signin-account"');
    expect(none).not.toContain('data-testid="signin-accounts-unavailable"');
    const unreadable = render(RunnerApprovals, {
      props: { list: list({ signin_accounts: null }), runners, ...handlers },
    }).body;
    expect(unreadable).toContain('data-testid="signin-accounts-unavailable"');
  });

  it("puts the token disclosure beside the controls without claiming the token is hidden", () => {
    const { body } = render(RunnerApprovals, { props: { list: list(), runners, ...handlers } });
    expect(body).toContain("lasts a year");
    expect(body).toContain("any");
    // The Mac copy is the app-owned item (harness/claude_key.rs), not one `security` made.
    expect(body).toContain("app-owned login-Keychain item");
    expect(body).not.toMatch(/read it without a prompt/);
    expect(body).not.toMatch(/token is hidden|cannot be read by/i);
  });

  it("says it is still reading, and only says it could not read once the read failed", () => {
    const reading = render(RunnerApprovals, { props: { list: null, pending: true, runners, ...handlers } }).body;
    expect(reading).toContain('data-testid="approvals-pending"');
    expect(reading).not.toContain("couldn't be read");
    const failed = render(RunnerApprovals, { props: { list: null, runners, ...handlers } }).body;
    expect(failed).toContain('data-testid="approvals-unavailable"');
  });
});
