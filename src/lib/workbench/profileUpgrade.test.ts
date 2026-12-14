import { describe, expect, it, vi } from "vitest";
vi.mock("./client", () => ({ request: vi.fn() }));
import {
  ensureProfileUpgradeConsent,
  type ProfileUpgradeIO,
  type ProfileUpgradeStatus,
} from "./profileUpgrade";

function makeStatus(overrides: Partial<ProfileUpgradeStatus> = {}): ProfileUpgradeStatus {
  return {
    needs_upgrade: true,
    current_version: 17,
    target_version: 18,
    consent: "pending",
    profile_path: "/Users/test/.config/waylode/workbench.sqlite",
    backup_path: "/Users/test/.config/waylode/workbench.sqlite.pre-schema-17.bak",
    ...overrides,
  };
}

describe("ensureProfileUpgradeConsent", () => {
  it("allows opening without prompting when profile does not need upgrade", async () => {
    const ask = vi.fn(async () => false);
    const io: ProfileUpgradeIO = {
      status: vi.fn(async () => makeStatus({ needs_upgrade: false, current_version: 18 })),
      confirm: vi.fn(async () => ({ upgraded: false, from: 18, to: 18, backup: null })),
      decline: vi.fn(async () => {}),
    };

    const result = await ensureProfileUpgradeConsent(ask, io);
    expect(result.allowed).toBe(true);
    expect(ask).not.toHaveBeenCalled();
    expect(io.confirm).not.toHaveBeenCalled();
    expect(io.decline).not.toHaveBeenCalled();
  });

  it("prompts with backup path and runs confirm when user approves schema 17 -> 18", async () => {
    const ask = vi.fn(async () => true);
    const io: ProfileUpgradeIO = {
      status: vi.fn(async () => makeStatus()),
      confirm: vi.fn(async () => ({
        upgraded: true,
        from: 17,
        to: 18,
        backup: "/Users/test/.config/waylode/workbench.sqlite.pre-schema-17.bak",
      })),
      decline: vi.fn(async () => {}),
    };

    const result = await ensureProfileUpgradeConsent(ask, io);
    expect(ask).toHaveBeenCalledTimes(1);
    const prompt = ask.mock.calls[0][0];
    expect(prompt.title).toContain("17");
    expect(prompt.title).toContain("18");
    expect(prompt.message).toContain("pre-schema-17.bak");
    expect(io.confirm).toHaveBeenCalledTimes(1);
    expect(io.decline).not.toHaveBeenCalled();
    expect(result.allowed).toBe(true);
    if (result.allowed) {
      expect(result.upgraded).toBe(true);
      expect(result.backup).toContain("pre-schema-17.bak");
    }
  });

  it("records decline and blocks open when user refuses schema 17 -> 18", async () => {
    const ask = vi.fn(async () => false);
    const io: ProfileUpgradeIO = {
      status: vi.fn(async () => makeStatus()),
      confirm: vi.fn(async () => ({ upgraded: true, from: 17, to: 18, backup: null })),
      decline: vi.fn(async () => {}),
    };

    const result = await ensureProfileUpgradeConsent(ask, io);
    expect(ask).toHaveBeenCalledTimes(1);
    expect(io.decline).toHaveBeenCalledTimes(1);
    expect(io.confirm).not.toHaveBeenCalled();
    expect(result.allowed).toBe(false);
    if (!result.allowed) {
      expect(result.declined).toBe(true);
      expect(result.message).toContain("untouched at schema 17");
      expect(result.message).toContain("Manvi will not start");
    }
  });
});
