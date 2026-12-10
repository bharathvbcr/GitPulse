import { invoke } from "../ipc/invoke";

/** Scope of a shared regex guard rule. Mirrors Rust `tool_config::GuardRuleScope`. */
export type GuardRuleScope = "command" | "file" | "both";

/** One regex rule enforced across hooked and PATH-shimmed agent vendors. */
export interface GuardRule {
  pattern: string;
  scope: GuardRuleScope;
  note?: string | null;
}

/** Shared cross-vendor regex rule table stored in `tools.json`. */
export interface GuardRulesConfig {
  always_deny: GuardRule[];
  always_ask: GuardRule[];
  always_allow: GuardRule[];
}

/** Enforcement tier reported for each supported vendor. */
export type VendorEnforcementTier = "native_hook" | "path_shim" | "ungated";

/** Live enforcement status for one supported agent vendor. */
export interface VendorGuardStatus {
  readonly vendor: string;
  readonly display_name: string;
  readonly tier: VendorEnforcementTier;
  readonly tier_label: string;
  readonly command_gate: boolean;
  readonly collision_guard: boolean;
  readonly signal_guard: boolean;
  readonly approval_bridge: boolean;
  readonly detail: string;
}

/** Live Antigravity PreToolUse version-gated canary diagnostics. */
export interface AgyPreToolUseCanary {
  readonly detected_version: string | null;
  readonly version_surface: "ide" | "cli" | "unknown";
  readonly passthrough_probe_passed: boolean;
  readonly enabled: boolean;
  readonly unlock_gate: string;
}

/** Combined live cross-vendor guard snapshot returned by `cmd_agent_guards_status`. */
export interface AgentGuardsStatusView {
  readonly vendors: VendorGuardStatus[];
  readonly antigravity_canary: AgyPreToolUseCanary;
  readonly guard_bin_ready: boolean;
  readonly rules: GuardRulesConfig;
}

/** Decision sent to `cmd_approval_ticket_resolve`. Mirrors Rust `ApprovalDecision`. */
export type ApprovalDecision = "allow_once" | "deny" | "deny_and_interrupt";

/** Resolution status returned by `cmd_approval_ticket_resolve`. Mirrors Rust `ResolveStatus`. */
export type ResolveStatus = "applied" | "not_applied";

/** Pending ticket summary returned by `cmd_approval_tickets_list`. */
export interface ApprovalTicketSummary {
  readonly ticket_id: string;
  readonly host_id: string;
  readonly session_id: string;
  readonly vendor: string;
  readonly dedup_key: string;
  readonly tool_name: string;
  readonly tool_summary: string;
  readonly cwd: string;
  readonly input_sha256: string;
  readonly canonical_input: string;
  readonly waiter_count: number;
  readonly issued_at: number;
  readonly expires_at: number;
}

/** Outcome returned by `cmd_approval_ticket_resolve`. */
export interface ResolveOutcome {
  readonly ticket_id: string;
  readonly status: ResolveStatus;
  readonly applied_decision?: ApprovalDecision | null;
  readonly reason?: string | null;
}

export type GuardRuleBucket = "always_deny" | "always_ask" | "always_allow";

export const EMPTY_GUARD_RULES: GuardRulesConfig = {
  always_deny: [],
  always_ask: [],
  always_allow: [],
};

const MAX_PATTERN_BYTES = 512;

/**
 * Client-side pre-check for inline regex validation in the rule editor.
 * Rust's linear-time `regex` crate performs the authoritative check on save,
 * including rejecting backreferences and lookarounds not supported by RE2/Rust.
 */
export function validateGuardPattern(pattern: string): string | null {
  const trimmed = pattern.trim();
  if (!trimmed) {
    return "Pattern cannot be empty.";
  }
  if (new TextEncoder().encode(trimmed).length > MAX_PATTERN_BYTES) {
    return `Pattern exceeds ${MAX_PATTERN_BYTES} bytes.`;
  }
  if (/\(\?[=!<]/.test(trimmed) || /\\[1-9]/.test(trimmed)) {
    return "Lookarounds and backreferences are not supported by the linear-time Rust regex engine.";
  }
  try {
    new RegExp(trimmed);
  } catch (err) {
    return err instanceof Error ? `Invalid regex: ${err.message}` : "Invalid regex syntax.";
  }
  return null;
}

/** Human-readable vendor badge label for an approval ticket. */
export function vendorDisplayName(vendor: string): string {
  switch (vendor.toLowerCase()) {
    case "claude":
      return "Claude Code";
    case "codex":
      return "Codex";
    case "cursor":
      return "Cursor";
    case "antigravity":
    case "agy":
      return "Antigravity";
    case "grok":
      return "Grok";
    default:
      return vendor || "Agent";
  }
}

export async function readAgentGuardsStatus(): Promise<AgentGuardsStatusView> {
  return invoke<AgentGuardsStatusView>("cmd_agent_guards_status");
}

export async function saveAgentGuardRules(rules: GuardRulesConfig): Promise<GuardRulesConfig> {
  return invoke<GuardRulesConfig>("cmd_agent_guards_save_rules", { rules });
}

export async function listApprovalTickets(): Promise<ApprovalTicketSummary[]> {
  return invoke<ApprovalTicketSummary[]>("cmd_approval_tickets_list");
}

export async function resolveApprovalTicket(
  ticketId: string,
  decision: ApprovalDecision,
  reason?: string,
): Promise<ResolveOutcome> {
  return invoke<ResolveOutcome>("cmd_approval_ticket_resolve", {
    ticketId,
    decision,
    ...(reason ? { reason } : {}),
  });
}
