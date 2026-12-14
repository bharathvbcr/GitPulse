import { describe, expect, it } from "vitest";
import {
  APP_SUFFIX,
  attributeWebKitProcesses,
  computeWakeupRates,
  extractFootprintMetrics,
  findApp,
  parsePs,
  sampleTree,
  summarize,
} from "./native-sample.mjs";

// Shaped from a real `ps -A -o pid=,ppid=,rss=,%cpu=,comm=` on 2026-10-07: the
// installed app had agent CLIs in its terminal tabs as children.
const PS = `
    1     0  12000   0.1 /sbin/launchd
21385     1 171344   1.5 /Applications/GitPulse.app/Contents/MacOS/gitpulse
21394 21385   6896   0.0 /Users/me/.local/bin/manvi
32846 21385 612512   0.1 /Users/me/.local/bin/claude
40000 32846  20000   0.2 /Applications/GitPulse.app/Contents/MacOS/gitpulse-mcp
40001 21385   3000   0.0 /Applications/GitPulse.app/Contents/MacOS/gitpulsed
50000     1 400000   3.0 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent
`;

const WAYLODE_PS = `
    1     0  12000   0.1 /sbin/launchd
10001     1 180000   0.4 /Applications/Waylode.app/Contents/MacOS/waylode
10002 10001  12000   0.1 /Applications/Waylode.app/Contents/MacOS/waylode-ptyd
10003 10001  18000   0.0 /Applications/Waylode.app/Contents/MacOS/waylode-mcp
10004 10002 120000   0.2 /bin/zsh
20001     1 240000   0.5 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent
20002     1  60000   0.2 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU
20003     1  24000   0.1 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.Networking.xpc/Contents/MacOS/com.apple.WebKit.Networking
99000     1 150000   0.1 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent
`;

const SAMPLE_FOOTPRINT = `
waylode [10001]: 64-bit    Footprint: 110 MB (16384 bytes per page)
    phys_footprint: 110 MB
    phys_footprint_peak: 145 MB
    ======================================================================
      Dirty      Clean  Reclaimable    Regions    Category
        ---        ---          ---        ---    ---
     50 MB       0 B        10 MB         12    WebKit Malloc
     20 MB       0 B         0 B           8    Malloc Small
`;

describe("native sampler", () => {
  it("keeps the app, its bundled helpers and the processes it hosts apart", () => {
    const tree = sampleTree(parsePs(PS), 21385);
    expect(tree).toEqual({
      app: { rssKib: 171344, cpu: 1.5 },
      // Bundled binaries count as GitPulse's own, wherever they sit in the tree.
      helpers: { processes: 2, rssKib: 23000, cpu: 0.2 },
      // An agent CLI in a terminal tab is the user's work, not GitPulse's.
      hosted: { processes: 2, rssKib: 619408, cpu: 0.1 },
    });
  });

  it("reports an exited app as no sample, not as zero memory", () => {
    expect(sampleTree(parsePs(PS), 99999)).toBeNull();
  });

  it("states the memory trend as a slope and names what it did not measure", () => {
    const hour = 3_600_000;
    const at = (h: number, mib: number) => ({ t: h * hour, app: { rssKib: mib * 1024, cpu: 1 } });
    const summary = summarize([at(0, 100), at(1, 110), at(2, 120), at(3, 130)]);
    expect(summary).toMatchObject({ samples: 4, hours: 3, appRssMib: { first: 100, last: 130, min: 100, max: 130 }, appCpuMean: 1 });
    expect(summary.appRssSlopeMibPerHour).toBeCloseTo(10);
    expect(summary.notMeasured).toMatch(/WKWebView/);
    expect(summarize([])).toEqual({ samples: 0 });
  });

  it("locates /Waylode.app/Contents/MacOS/waylode and attributes waylode-ptyd and WebKit processes", () => {
    expect(APP_SUFFIX).toBe("/Waylode.app/Contents/MacOS/waylode");
    const rows = parsePs(WAYLODE_PS);
    expect(findApp(rows)).toBe(10001);

    // Pre-existing Safari WebContent (99000) is excluded by beforePids.
    const attributed = attributeWebKitProcesses(rows, { beforePids: [1, 99000] });
    expect(attributed.webContent.map((r) => r.pid)).toEqual([20001]);
    expect(attributed.gpu.map((r) => r.pid)).toEqual([20002]);
    expect(attributed.networking.map((r) => r.pid)).toEqual([20003]);

    const fp = extractFootprintMetrics(SAMPLE_FOOTPRINT);
    expect(fp.physFootprintBytes).toBe(110 * 1024 * 1024);
    expect(fp.dirtyBytes).toBe(70 * 1024 * 1024);
    expect(fp.webkitMallocDirtyBytes).toBe(50 * 1024 * 1024);

    const footprintByPid = new Map([
      [10001, fp],
      [20001, { physFootprintBytes: 90 * 1024 * 1024, physFootprintPeakBytes: 120 * 1024 * 1024, dirtyBytes: 60 * 1024 * 1024, webkitMallocDirtyBytes: 40 * 1024 * 1024 }],
      [20002, { physFootprintBytes: 30 * 1024 * 1024, physFootprintPeakBytes: 40 * 1024 * 1024, dirtyBytes: 25 * 1024 * 1024, webkitMallocDirtyBytes: null }],
    ]);
    const rusageByPid = new Map([[10001, { interruptWakeups: 100, pkgIdleWakeups: 20 }]]);

    const tree = sampleTree(rows, 10001, { beforePids: [1, 99000], footprintByPid, rusageByPid });
    expect(tree).not.toBeNull();
    expect(tree?.ptyd).toMatchObject({ processes: 1, pids: [10002], rssKib: 12000 });
    expect(tree?.helpers).toMatchObject({ processes: 1, rssKib: 18000 });
    expect(tree?.hosted).toMatchObject({ processes: 1, rssKib: 120000 });
    expect(tree?.webkit?.webContent).toMatchObject({ processes: 1, pids: [20001], dirtyBytes: 60 * 1024 * 1024 });
    expect(tree?.webkit?.gpu).toMatchObject({ processes: 1, pids: [20002], dirtyBytes: 25 * 1024 * 1024 });
    expect(tree?.webkit?.networking).toMatchObject({ processes: 1, pids: [20003] });
    expect(tree?.rusage).toEqual({ interruptWakeups: 100, pkgIdleWakeups: 20 });
  });

  it("computes App + WebContent phys_footprint slope, dirty WebContent+GPU, and wakeup rates", () => {
    const hour = 3_600_000;
    const mib = 1024 * 1024;
    const makeSample = (h: number, appPhys: number, wcPhys: number, intWkups: number, pkgWkups: number) => ({
      t: h * hour,
      app: { rssKib: 100 * 1024, cpu: 0.2, physFootprintBytes: appPhys * mib },
      ptyd: { processes: 1, pids: [2], rssKib: 10 * 1024, cpu: 0.05, physFootprintBytes: 8 * mib },
      webkit: {
        webContent: { processes: 1, pids: [3], rssKib: 80 * 1024, cpu: 0.1, physFootprintBytes: wcPhys * mib, dirtyBytes: 60 * mib },
        gpu: { processes: 1, pids: [4], rssKib: 30 * 1024, cpu: 0.05, physFootprintBytes: 25 * mib, dirtyBytes: 20 * mib },
        networking: { processes: 1, pids: [5], rssKib: 15 * 1024, cpu: 0.01, physFootprintBytes: 12 * mib, dirtyBytes: 8 * mib },
      },
      rusage: { interruptWakeups: intWkups, pkgIdleWakeups: pkgWkups },
    });

    const samples = [
      makeSample(0, 100, 100, 0, 0),
      makeSample(1, 102, 103, 7200, 3600),
      makeSample(2, 104, 106, 14400, 7200),
    ];
    const summary = summarize(samples);
    expect(summary.webkitAttributed).toBe(true);
    expect(summary.notMeasured).toBeNull();
    expect(summary.appPlusWebContentPhysFootprintSlopeMibPerHour).toBeCloseTo(5.0);
    expect(summary.dirtyWebContentPlusGpuMibMean).toBeCloseTo(80.0);
    expect(summary.wakeups).toEqual({
      windowSeconds: 7200,
      interruptWakeupsPerSec: 2.0,
      pkgIdleWakeupsPerSec: 1.0,
    });
    expect(computeWakeupRates([samples[0]])).toBeNull();
  });
});

