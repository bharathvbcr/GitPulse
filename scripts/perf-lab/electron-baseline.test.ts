import { describe, expect, it } from "vitest";
import { pairedConfidenceInterval95, sampleElectronRssMib, tCritical95 } from "./electron-baseline.mjs";

const ELECTRON_PS = `
    1     0  12000   0.1 /sbin/launchd
31001     1 160000   0.4 /Applications/Visual Studio Code.app/Contents/MacOS/Electron
31002 31001 210000   0.8 /Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper (Renderer).app/Contents/MacOS/Code Helper (Renderer)
31003 31001  90000   0.2 /Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper (GPU).app/Contents/MacOS/Code Helper (GPU)
31004 31001  40000   0.1 /Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper (Plugin).app/Contents/MacOS/Code Helper (Plugin)
31005 31001  80000   0.1 /bin/zsh
`;

describe("electron baseline harness", () => {
  it("computes paired 95% confidence interval and detects when Waylode beats Electron", () => {
    const waylode = [210, 215, 212, 218, 214, 216, 213, 217, 215, 211];
    const electron = [480, 490, 475, 488, 482, 495, 478, 492, 484, 486];
    const ci = pairedConfidenceInterval95(waylode, electron);
    expect(ci.n).toBe(10);
    expect(ci.tCrit).toBeCloseTo(2.262, 3);
    expect(ci.meanDiff).toBeLessThan(-250);
    expect(ci.ci95High).toBeLessThan(0);
    expect(ci.waylodeBeatsBeyondCi95).toBe(true);
  });

  it("returns waylodeBeatsBeyondCi95=false when the 95% CI crosses zero", () => {
    const waylode = [300, 320, 290, 310, 305];
    const electron = [305, 310, 300, 295, 302];
    const ci = pairedConfidenceInterval95(waylode, electron);
    expect(ci.ci95Low).toBeLessThan(0);
    expect(ci.ci95High).toBeGreaterThan(0);
    expect(ci.waylodeBeatsBeyondCi95).toBe(false);
  });

  it("rejects mismatched or too-short paired arrays", () => {
    expect(() => pairedConfidenceInterval95([1, 2], [1])).toThrow(/equal length/);
    expect(() => pairedConfidenceInterval95([1], [2])).toThrow(/at least 2/);
    expect(tCritical95(40)).toBe(1.96);
  });

  it("sums Electron main and helper processes while excluding hosted shells", () => {
    const rss = sampleElectronRssMib(ELECTRON_PS);
    expect(rss.processes).toBe(4);
    expect(rss.pids).toEqual([31001, 31002, 31003, 31004]);
    expect(rss.rssMib).toBeCloseTo((160000 + 210000 + 90000 + 40000) / 1024);
  });
});
