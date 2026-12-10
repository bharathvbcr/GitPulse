import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SpendBreakerSettings from "./SpendBreakerSettings.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "SpendBreakerSettings.svelte"),
  "utf8",
);

describe("SpendBreakerSettings", () => {
  it("documents per-repository daily cap scoping and asynchronous CLI transcript ingestion", () => {
    const { body } = render(SpendBreakerSettings, {
      props: { active: false, repoPath: null },
    });
    expect(body).toContain('data-testid="spend-breaker-settings"');
    expect(body).toContain('data-testid="spend-breaker-scope-note"');
    expect(body).toMatch(/scoped per repository/i);
    expect(body).toContain(".devcouncil/ledger.sqlite");
    expect(body).toMatch(/asynchronously/i);
    expect(body).toMatch(/transcript/i);
  });

  it("renders daily cap, session cap, toggle, and save controls wired to spendApi", () => {
    const { body } = render(SpendBreakerSettings, {
      props: { active: false, repoPath: null },
    });
    expect(body).toContain('data-testid="spend-daily-cap-input"');
    expect(body).toContain('data-testid="spend-session-cap-input"');
    expect(body).toContain('data-testid="spend-breaker-save"');
    expect(source).toContain("spendApi.summary");
    expect(source).toContain("spendApi.saveBreakers");
  });
});
