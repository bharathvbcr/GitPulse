import { describe, expect, it } from "vitest";
import {
  APPROVAL_SAFETY,
  ApprovalSafetyGate,
  STRICT_APPROVAL_SAFETY_DEFAULTS,
  allowDisarmReason,
  formatWaitElapsed,
  resolveApprovalSafetyContract,
  validateAllowReason,
  validateGrantReason,
  validateWriteIn,
} from "./approvalSafety";

describe("approvalSafety contract and policy engine", () => {
  it("loads the Manvi v1 contract with strict safety constants", () => {
    expect(APPROVAL_SAFETY.schema_version).toBe(1);
    expect(APPROVAL_SAFETY.owner).toBe("Manvi");
    expect(APPROVAL_SAFETY.quiet_gate_ms).toBe(400);
    expect(APPROVAL_SAFETY.default_option).toBe("deny");
    expect(APPROVAL_SAFETY.require_non_empty_allow_reason).toBe(true);
    expect(APPROVAL_SAFETY.require_non_empty_write_in).toBe(true);
    expect(APPROVAL_SAFETY.reject_blank_grant_reason).toBe(true);
    expect(APPROVAL_SAFETY.disarm_allow_on_hidden_bytes).toBe(true);
    expect(APPROVAL_SAFETY.disarm_allow_on_unread_subject).toBe(true);
    expect(APPROVAL_SAFETY.subject_row_budget).toBe(8);
    expect(APPROVAL_SAFETY.diff_preview_collapsed_lines).toBe(8);
    expect(APPROVAL_SAFETY.diff_preview_expanded_lines).toBe(40);
  });

  it("falls back safely to strict defaults on unknown schema version or weakened values", () => {
    expect(resolveApprovalSafetyContract({ schema_version: 99, quiet_gate_ms: 0 })).toEqual(
      STRICT_APPROVAL_SAFETY_DEFAULTS,
    );
    expect(resolveApprovalSafetyContract(null)).toEqual(STRICT_APPROVAL_SAFETY_DEFAULTS);
    const clamped = resolveApprovalSafetyContract({ schema_version: 1, quiet_gate_ms: 50, default_option: "allow" });
    expect(clamped.quiet_gate_ms).toBe(400);
    expect(clamped.default_option).toBe("deny");
  });

  it("enforces the 400 ms quiet gate, restarts on refused input, and drops first input on return after leave()", () => {
    let now = 1000;
    const gate = new ApprovalSafetyGate(APPROVAL_SAFETY, () => now);

    // Unpainted: always refused.
    expect(gate.admit()).toBe(false);

    // First paint starts the 400 ms quiet gate.
    gate.markPainted();
    now = 1200;
    expect(gate.admit()).toBe(false); // refused input restarts quietFrom to 1200

    now = 1500; // only 300 ms since refused input at 1200
    expect(gate.admit()).toBe(false); // restarts quietFrom to 1500

    now = 1900; // 400 ms since 1500
    expect(gate.admit()).toBe(true);
    expect(gate.isArmed).toBe(true);

    // Leaving pane or becoming inert closes the gate and marks returned.
    gate.leave();
    expect(gate.isArmed).toBe(false);
    expect(gate.isPainted).toBe(false);
    expect(gate.isReturned).toBe(true);

    // Second leave() while away is idempotent and keeps returned = true.
    gate.leave();
    expect(gate.isReturned).toBe(true);

    // Returning to pane: first input is dropped even after 400 ms and restarts quiet gate.
    now = 2000;
    gate.markPainted();
    now = 2500;
    expect(gate.admit()).toBe(false);
    expect(gate.isReturned).toBe(false);

    now = 2899;
    expect(gate.admit()).toBe(false); // restarts at 2899
    now = 3299;
    expect(gate.admit()).toBe(true);
  });

  it("disarms Allow for non-grantable rules, hiddenBytes, and unread long subjects", () => {
    expect(
      allowDisarmReason({ grantable: false, subjectOverflow: false, subjectEndPainted: true }),
    ).toBe("not_grantable");
    expect(
      allowDisarmReason({ grantable: true, hiddenBytes: 65536, subjectOverflow: false, subjectEndPainted: true }),
    ).toBe("hidden_bytes");
    expect(
      allowDisarmReason({ grantable: true, subjectOverflow: true, subjectEndPainted: false }),
    ).toBe("subject_unread");
    expect(
      allowDisarmReason({ grantable: true, subjectOverflow: true, subjectEndPainted: true }),
    ).toBeNull();
  });

  it("rejects empty and whitespace-only allow reasons, write-ins, and grant reasons", () => {
    expect(validateAllowReason("")).not.toBeNull();
    expect(validateAllowReason("   \t\n ")).not.toBeNull();
    expect(validateAllowReason("safe read-only command")).toBeNull();

    expect(validateWriteIn("")).not.toBeNull();
    expect(validateWriteIn("   ")).not.toBeNull();
    expect(validateWriteIn("Use PostgreSQL")).toBeNull();

    expect(validateGrantReason("")).not.toBeNull();
    expect(validateGrantReason("   ")).not.toBeNull();
    expect(validateGrantReason("release verification build")).toBeNull();
  });

  it("formats elapsed wait times cleanly", () => {
    expect(formatWaitElapsed(null, 5000)).toBe("0s");
    expect(formatWaitElapsed(1000, 15_400)).toBe("14s");
    expect(formatWaitElapsed(1000, 126_000)).toBe("2m 05s");
  });
});
