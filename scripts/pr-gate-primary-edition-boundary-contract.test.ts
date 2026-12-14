import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

const REPO_ROOT = resolve(import.meta.dirname, "..");

const NEW_PRIMARY_FILES = [
  "src-tauri/src/github/pr_gate.rs",
  "src-tauri/src/workbench/pre_review.rs",
  "src-tauri/src/workbench/pre_review_agent.rs",
  "src/lib/components/github/PrGateTab.svelte",
  "src/lib/components/github/PullRequestDetail.svelte",
  "src/lib/components/AttemptReview.svelte",
  "src/lib/workbench/attemptReview.ts",
];

const FORBIDDEN_PATTERNS: Array<{ label: string; regex: RegExp }> = [
  { label: "RelayCapability", regex: /\bRelayCapability\b/ },
  { label: "is_primary_offline", regex: /\bis_primary_offline\b/ },
  { label: "evaluate_capability_gate", regex: /\bevaluate_capability_gate\b/ },
  { label: "RemoteControlConfig", regex: /\bRemoteControlConfig\b/ },
  { label: "gitpulse-relay", regex: /gitpulse-relay/i },
  { label: "relay_client", regex: /\brelay_client\b/ },
  { label: "labs/ path", regex: /\blabs\// },
  { label: "telemetry", regex: /\btelemetry\b/i },
  { label: "posthog / analytics", regex: /\b(posthog|mixpanel|amplitude|segment)\b/i },
  { label: "paywall / sign-in gate", regex: /\b(paywall|require_sign_in|requires_login)\b/i },
];

function stripComments(source: string): string {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/\/\/[^\n]*/g, "")
    .replace(/<!--[\s\S]*?-->/g, "");
}

describe("Primary edition-boundary contract for PR Gate + BYOK inspect", () => {
  for (const relPath of NEW_PRIMARY_FILES) {
    it(`${relPath} contains zero relay, telemetry, paywall, or Labs capability-gate references`, () => {
      const source = stripComments(readFileSync(resolve(REPO_ROOT, relPath), "utf8"));
      for (const { label, regex } of FORBIDDEN_PATTERNS) {
        expect(source, `${relPath} must not reference ${label}`).not.toMatch(regex);
      }
    });
  }

  it("Tier 2 BYOK orchestrator never constructs raw HTTP LLM provider clients", () => {
    const source = stripComments(
      readFileSync(resolve(REPO_ROOT, "src-tauri/src/workbench/pre_review_agent.rs"), "utf8"),
    );
    expect(source).not.toMatch(/\breqwest\b/);
    expect(source).not.toMatch(/api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis/);
  });

  it("Tier 1 PR Gate never spawns raw std::process::Command", () => {
    for (const relPath of [
      "src-tauri/src/github/pr_gate.rs",
      "src-tauri/src/workbench/pre_review.rs",
      "src-tauri/src/workbench/pre_review_agent.rs",
    ]) {
      const source = stripComments(readFileSync(resolve(REPO_ROOT, relPath), "utf8"));
      expect(source, `${relPath} must use process_utils instead of std::process::Command`).not.toMatch(
        /std::process::Command/,
      );
    }
  });
});
