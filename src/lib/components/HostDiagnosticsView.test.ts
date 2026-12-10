import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import HostDiagnosticsView from "./HostDiagnosticsView.svelte";
import { HEALTH_SECTIONS, HOST_DIAGNOSTICS_SECTIONS } from "../health/sections";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "HostDiagnosticsView.svelte"),
  "utf8",
);

describe("HostDiagnosticsView", () => {
  it("renders machine-wide host diagnostics independently of any open repository", () => {
    const body = render(HostDiagnosticsView).body;
    expect(body).toContain('data-testid="host-diagnostics-view"');
    expect(body).toContain('data-testid="host-diagnostics-body"');
    expect(body).toContain("Host Diagnostics");
    expect(body).toContain("independent of any repository scan");
    expect(body).toContain('id="host-load"');
  });

  it("hosts HostLoadSection, HostReliefSection, and TerminalIncidentsSection inside PageBody", () => {
    expect(source).toContain("<PageBody");
    expect(source).toContain("<HostLoadSection />");
    expect(source).toContain("<HostReliefSection />");
    expect(source).toContain("<TerminalIncidentsSection />");
  });

  it("keeps host diagnostics sections out of per-repository HEALTH_SECTIONS", () => {
    const repoIds = HEALTH_SECTIONS.map((s) => s.id);
    expect(repoIds).not.toContain("host-load");
    expect(repoIds).not.toContain("terminal-incidents");
    expect(HOST_DIAGNOSTICS_SECTIONS.map((s) => s.id)).toEqual([
      "terminal-incidents",
      "host-load",
    ]);
  });
});
