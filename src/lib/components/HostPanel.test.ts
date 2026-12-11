import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import HostPanel from "./HostPanel.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "HostPanel.svelte"),
  "utf8",
);

describe("HostPanel", () => {
  it("renders Host load, Memory protection, and Terminal incidents immediately with no repository open", () => {
    const { body } = render(HostPanel);
    expect(body).toContain('data-testid="host-panel"');
    expect(body).toContain("Host");
    expect(body).toContain('data-host-section="host-load"');
    expect(body).toContain("Host load");
    expect(body).toContain('data-testid="host-load"');
    expect(body).toContain('data-testid="host-relief"');
    expect(body).toContain("Memory protection");
    expect(body).toContain('data-host-section="terminal-incidents"');
    expect(body).toContain("Terminal incidents");
  });

  it("uses PageHeader and PageBody without shownReport gating", () => {
    expect(source).toContain("<PageHeader");
    expect(source).toContain("<PageBody>");
    expect(source).not.toContain("shownReport");
  });
});
