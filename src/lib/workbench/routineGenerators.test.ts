import { describe, expect, it } from "vitest";
import {
  PINNED_CHECKOUT_ACTION,
  generateCliCommand,
  generateCronCommand,
  generateGitHubActionsYaml,
  slugifyRoutineId,
} from "./routineGenerators";

describe("routineGenerators", () => {
  it("generates a valid GitHub Actions workflow with pinned actions and secrets", () => {
    const yaml = generateGitHubActionsYaml(
      {
        id: "nightly-audit",
        name: "Nightly Audit",
        provider: "claude",
        branch_target: "main",
      },
      { schedule: "weekdays" },
    );

    expect(yaml).toContain('name: "Waylode Routine: Nightly Audit"');
    expect(yaml).toContain('cron: "0 9 * * 1-5"');
    expect(yaml).toContain("workflow_dispatch: {}");
    expect(yaml).toContain(`uses: ${PINNED_CHECKOUT_ACTION}`);
    expect(yaml).toContain("ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}");
    expect(yaml).toContain('ref: "main"');
    expect(yaml).toContain("waylode routine run nightly-audit --json");
    expect(yaml).not.toContain("gh pr merge");
    expect(yaml).not.toContain("--auto");
  });

  it("maps provider tokens to their respective GitHub Secrets", () => {
    const codexYaml = generateGitHubActionsYaml(
      { id: "lint-fix", name: "Lint Fix", provider: "codex" },
      { schedule: "daily" },
    );
    expect(codexYaml).toContain("OPENAI_API_KEY: ${{ secrets.OPENAI_API_KEY }}");

    const agyYaml = generateGitHubActionsYaml(
      { id: "docs-check", name: "Docs Check", provider: "agy" },
      { schedule: "weekly" },
    );
    expect(agyYaml).toContain("GEMINI_API_KEY: ${{ secrets.GEMINI_API_KEY }}");
  });

  it("supports optional pull_request label filter", () => {
    const yaml = generateGitHubActionsYaml(
      { id: "pr-review", name: "PR Review", provider: "claude", branch_target: "main" },
      { schedule: "daily", prLabel: "waylode-routine" },
    );
    expect(yaml).toContain("pull_request:");
    expect(yaml).toContain("types: [labeled]");
    expect(yaml).toContain("github.event.label.name == 'waylode-routine'");
  });

  it("generates deterministic cron and CLI commands", () => {
    expect(generateCliCommand("nightly-audit")).toBe("waylode routine run nightly-audit");
    expect(generateCronCommand("nightly-audit", "weekdays")).toBe(
      "0 9 * * 1-5 waylode routine run nightly-audit",
    );
    expect(generateCronCommand("nightly-audit", "hourly")).toBe(
      "0 * * * * waylode routine run nightly-audit",
    );
  });

  it("rejects unsafe routine IDs to prevent command injection", () => {
    expect(() => generateCliCommand("bad; rm -rf /")).toThrow();
    expect(() =>
      generateGitHubActionsYaml(
        { id: "../evil", name: "Evil", provider: "claude" },
        { schedule: "daily" },
      ),
    ).toThrow();
  });

  it("slugifies display names into valid routine IDs", () => {
    expect(slugifyRoutineId("Nightly Security Audit!")).toBe("nightly-security-audit");
    expect(slugifyRoutineId("   ")).toBe("routine");
  });
});
