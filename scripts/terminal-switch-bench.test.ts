import { describe, expect, it } from "vitest";
import { parseFootprint } from "./footprint-summary.mjs";
import { computeFootprintDelta, parseCliArgs, summarize, summarizeReport } from "./terminal-switch-bench.mjs";

const trial = (index: number, arm: "held" | "fresh", firstDrawMs: number, extra: Record<string, unknown> = {}) => ({
  kind: "trial", arm, index, syncMs: arm === "fresh" ? 5 : 0, firstDrawMs, frameMs: 50, hiddenState: arm === "held" ? "webgl" : "dom", sameCanvas: arm === "held", ...extra,
});

describe("terminal switch bench summary", () => {
  it("pairs each held trial with the fresh one beside it in the A B B A order", () => {
    const lines = summarize([trial(0, "held", 17), trial(1, "fresh", 24), trial(2, "fresh", 23), trial(3, "held", 18)]);
    expect(lines).toContain("pairs        fresh slower in 2/2, firstDraw gap min=5.0 med=7.0 max=7.0 ms");
  });

  it("counts a pair where the fresh show was faster, so a gap inside the noise shows as one", () => {
    const lines = summarize([trial(0, "held", 20), trial(1, "fresh", 19), trial(2, "fresh", 22), trial(3, "held", 17)]);
    expect(lines.find((line) => line.startsWith("pairs"))).toContain("fresh slower in 1/2");
  });

  it("reports each arm's order statistics on its own", () => {
    const lines = summarize([trial(0, "held", 17), trial(1, "fresh", 30), trial(2, "fresh", 20), trial(3, "held", 19)]);
    expect(lines).toContain("firstDrawMs  held   n=2 min=17.0 med=19.0 p90=19.0 max=19.0");
    expect(lines).toContain("firstDrawMs  fresh  n=2 min=20.0 med=30.0 p90=30.0 max=30.0");
  });

  it("prints the footprint of one held context", () => {
    const [line] = summarize([{ kind: "memory", dpr: 2, cols: 120, rows: 40, drawingBufferBytes: 11 * 1048576, atlasPages: 1, atlasPageSizes: "512x512", atlasBytes: 1048576, maxTextureSize: 16384, maxAtlasPages: 16 }]);
    expect(line).toBe("footprint    dpr=2 120x40 drawingBuffer=11.0 MiB atlas=1 page(s) 512x512 = 1.0 MiB maxTexture=16384 maxPages=16");
  });

  it("reports multi-pane fitMs, dispersion metrics, paired frameMs deltas, and aggregate GPU buffers", () => {
    const rows = [
      trial(0, "held", 16, { fitMs: 1.2, frameMs: 33, panes: 4, paneIndex: 0 }),
      trial(1, "fresh", 23, { fitMs: 1.4, frameMs: 50, panes: 4, paneIndex: 0 }),
      trial(2, "fresh", 25, { fitMs: 1.5, frameMs: 51, panes: 4, paneIndex: 1 }),
      trial(3, "held", 17, { fitMs: 1.1, frameMs: 34, panes: 4, paneIndex: 1 }),
      { kind: "memory", dpr: 2, cols: 120, rows: 40, panes: 4, heldContexts: 4, drawingBufferBytes: 42 * 1048576, atlasPages: 1, atlasPageSizes: "512x512", atlasBytes: 1048576, maxTextureSize: 16384, maxAtlasPages: 16 },
    ];
    const lines = summarize(rows);
    expect(lines.some((line) => line.startsWith("fitMs        held"))).toBe(true);
    expect(lines.some((line) => line.startsWith("dispersion   firstDrawMs  held"))).toBe(true);
    expect(lines.some((line) => line.startsWith("framePairs   fresh slower in 2/2, frameMs gap min=17.0 med=17.0"))).toBe(true);
    expect(lines.some((line) => line.includes("panes=4 heldContexts=4 drawingBuffer=42.0 MiB"))).toBe(true);

    const report = summarizeReport(rows);
    expect(report.panes).toBe(4);
    expect(report.pairs.frameFreshSlower).toBe(2);
    expect(report.pairs.frameGapMs?.median).toBeCloseTo(17);
    expect(report.metrics.fitMs.held?.median).toBeCloseTo(1.15);
  });

  it("parses positional and flag CLI options including --panes, --out, and --footprint", () => {
    expect(parseCliArgs(["webkit", "10", "180", "--panes", "4", "--out", "/tmp/report.json", "--footprint"])).toEqual({
      engine: "webkit",
      trials: 10,
      seconds: 180,
      panes: 4,
      out: "/tmp/report.json",
      footprint: true,
      footprintPid: null,
      footprintHeld: null,
      footprintFresh: null,
    });
    expect(() => parseCliArgs(["chrome", "--panes", "9"])).toThrow(/between 1 and 8/);
    expect(() => parseCliArgs(["chrome", "--panes", "0"])).toThrow(/between 1 and 8/);
  });

  it("computes macOS phys_footprint and graphics dirty deltas between held and fresh captures", () => {
    const held = parseFootprint([
      " 148 MB        0 B       10 MB        398    Owned physical footprint (unmapped) (graphics)",
      "    phys_footprint: 620 MB",
      "    phys_footprint_peak: 700 MB",
    ].join("\n"));
    const fresh = parseFootprint([
      "  68 MB        0 B       10 MB        210    Owned physical footprint (unmapped) (graphics)",
      "    phys_footprint: 540 MB",
      "    phys_footprint_peak: 680 MB",
    ].join("\n"));
    const delta = computeFootprintDelta(held, fresh);
    expect(delta.delta.physFootprintBytes).toBe(80 * 1048576);
    expect(delta.delta.physFootprintPeakBytes).toBe(20 * 1048576);
    expect(delta.delta.graphicsDirtyBytes).toBe(80 * 1048576);

    const lines = summarize([], { footprintDelta: delta });
    expect(lines).toContain("physFootprint held-fresh phys_footprint=+80.0 MiB peak=+20.0 MiB graphics=+80.0 MiB");
  });
});
