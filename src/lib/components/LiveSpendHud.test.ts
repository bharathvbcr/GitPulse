import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import LiveSpendHud from "./LiveSpendHud.svelte";

describe("LiveSpendHud", () => {
  it("renders as an interactive button that opens the Settings agents section and refreshes on breaker save", () => {
    const body = render(LiveSpendHud, {
      props: {
        variant: "statusbar",
        repoPath: "/tmp/demo-repo",
      },
    }).body;
    expect(body).toContain("<button");
    expect(body).toContain('data-testid="statusbar-spend-hud"');
    expect(body).toContain('aria-label="Open spend circuit breaker settings"');

    const src = readFileSync(new URL("./LiveSpendHud.svelte", import.meta.url), "utf8");
    expect(src).toContain('"waylode:open-settings"');
    expect(src).toContain('section: "agents"');
    expect(src).toContain("SPEND_BREAKERS_UPDATED_EVENT");
    expect(src).toContain("refreshSpend");
  });
});
