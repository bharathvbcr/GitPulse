import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import RoutinesPanel from "./RoutinesPanel.svelte";

vi.mock("../../ipc/invoke", () => ({
  invoke: vi.fn().mockResolvedValue(JSON.stringify({ ok: true, routines: [], runs: [] })),
}));

const source = readFileSync(new URL("./RoutinesPanel.svelte", import.meta.url), "utf8");

describe("RoutinesPanel", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "RoutinesPanel.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders background service health, definitions, and synced run logs sections", () => {
    const { body } = render(RoutinesPanel, { props: { active: false } });
    expect(body).toContain("Routines");
    expect(body).toContain("Background daemon service");
    expect(body).toContain("Definitions");
    expect(body).toContain("Synced run logs");
    expect(body).toContain("Install &amp; enable");
  });
});
