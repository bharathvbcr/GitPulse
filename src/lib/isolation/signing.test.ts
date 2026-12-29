// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { render } from "svelte/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke: invokeMock }));
vi.mock("../platform", () => ({ isTauri: () => true }));

import IsolationSettingsSection from "../components/IsolationSettingsSection.svelte";
import {
  DEFAULT_ISOLATION_POLICY,
  isolationStore,
  readGitSigningSettings,
  resetIsolationStore,
  saveIsolationPolicy,
} from "../stores/isolationStore";
import { signingChoice, signingStatus, withoutSigning, withSigning } from "./signing";
import type { IsolationPolicy } from "./types";

const confirmed: IsolationPolicy = {
  ...DEFAULT_ISOLATION_POLICY,
  scoped_git_signing: true,
  host_signing_profile: {
    format: "openpgp",
    signing_key: "ABCDEF",
    program: "/opt/homebrew/Cellar/gnupg/2.5.0/bin/gpg",
    program_sha256: "00",
  },
};

beforeEach(() => {
  invokeMock.mockReset();
  resetIsolationStore();
});

describe("commit signing setting", () => {
  it("is in the isolation settings, so signing can be set up in the app", () => {
    const { body } = render(IsolationSettingsSection, { props: { active: false } });
    expect(body).toContain("Commit signing");
    expect(body).toContain("Read my git settings");
    expect(body).toContain("Off. Sandboxed sessions do not sign.");
    expect(body).toContain("those whose program brings no sandbox of its own, and sessions in containers");
    expect(body).toContain("Claude Code, Codex and Antigravity in their own sandboxes, Manvi threads");
    expect(body).toContain("including the repository's own, which can choose the signing program, as in any terminal.");
    expect(body).toContain("Outside Waylode's own sandbox, git there follows");
    expect(body).toContain("a commit that needs a signature fails while signing is on.");
  });

  it("says what is confirmed, and that nothing is when the profile has no digest", () => {
    expect(signingStatus(confirmed)).toBe(
      "On: /opt/homebrew/Cellar/gnupg/2.5.0/bin/gpg, ABCDEF, openpgp.",
    );
    const profile = { format: "ssh" as const, signing_key: "/h/.ssh/id", program: "/usr/bin/ssh-keygen" };
    expect(signingStatus({ ...confirmed, host_signing_profile: profile })).toBe(
      "On, but no program and key are confirmed: commits that need a signature fail.",
    );
    expect(signingStatus({ ...confirmed, host_signing_profile: { ...profile, program_sha256: "00" } })).toContain(
      "key file /h/.ssh/id",
    );
  });

  it("fills the form from git's settings, and offers none for x509", () => {
    const read = { format: "openpgp", program: "/usr/bin/gpg", signing_key: "AB", problem: null };
    expect(signingChoice(read)).toEqual({ format: "openpgp", program: "/usr/bin/gpg", signing_key: "AB" });
    expect(signingChoice({ ...read, format: "x509" })).toBeNull();
  });

  it("never sends a digest of its own, so the app takes it and asks", () => {
    const next = withSigning(confirmed, { format: "openpgp", program: " /usr/bin/gpg ", signing_key: " AB " });
    expect(next.host_signing_profile).toEqual({ format: "openpgp", program: "/usr/bin/gpg", signing_key: "AB" });
    expect(next.scoped_git_signing).toBe(true);
    const off = withoutSigning(confirmed);
    expect(off.scoped_git_signing).toBe(false);
    expect("host_signing_profile" in off).toBe(false);
  });

  it("reads git's settings without saving anything", async () => {
    const found = { format: "ssh", program: "/usr/bin/ssh-keygen", signing_key: "/h/id", problem: null };
    invokeMock.mockResolvedValueOnce(found);
    await expect(readGitSigningSettings()).resolves.toEqual(found);
    expect(invokeMock.mock.calls).toEqual([["cmd_isolation_signing_settings"]]);
  });

  it("shows why settings could not be read, or were not confirmed", async () => {
    invokeMock.mockRejectedValueOnce(new Error("could not read git's settings"));
    await expect(readGitSigningSettings()).resolves.toBeNull();
    expect(get(isolationStore).error).toContain("could not read");

    invokeMock.mockRejectedValueOnce(new Error("signing was not confirmed"));
    await expect(saveIsolationPolicy(confirmed)).resolves.toBeNull();
    expect(get(isolationStore).error).toContain("not confirmed");
    expect(get(isolationStore).savedPolicy.scoped_git_signing).toBeUndefined();
  });
});
