import { describe, expect, it } from "vitest";
import {
  APP_SUFFIX,
  attributeWebKitXpc,
  findApp,
  launchctlOwnedBy,
  parsePs,
  sampleTree,
  summarize,
} from "./native-sample.mjs";

// Shaped from a real `ps -A -o pid=,ppid=,rss=,%cpu=,comm=` after the Waylode
// rename: the installed app has bundled helpers, terminal-hosted agent CLIs,
// and launchd-owned WKWebView XPC processes.
const PS = `
    1     0  12000   0.1 /sbin/launchd
21385     1 171344   1.5 /Applications/Waylode.app/Contents/MacOS/waylode
21394 21385   6896   0.0 /Users/me/.local/bin/manvi
32846 21385 612512   0.1 /Users/me/.local/bin/claude
40000 32846  20000   0.2 /Applications/Waylode.app/Contents/MacOS/waylode-mcp
40001 21385   3000   0.0 /Applications/Waylode.app/Contents/MacOS/wayloded
50000     1 400000   3.0 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent
50001     1  48000   0.4 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.Networking.xpc/Contents/MacOS/com.apple.WebKit.Networking
50002     1 250000   1.2 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent
`;

const FOOTPRINT_WEBCONTENT = `
  Dirty      Clean  Reclaimable    Regions    Category
    ---        ---          ---        ---    ---
 120 MB        0 B        24 MB         95    WebKit Malloc
  40 MB        0 B          0 B        410    Untagged
    ---        ---          ---        ---    ---
 160 MB        0 B        24 MB        505    TOTAL

Auxiliary data:
    phys_footprint: 160 MB
    phys_footprint_peak: 210 MB
`;

const FOOTPRINT_NETWORKING = `
  Dirty      Clean  Reclaimable    Regions    Category
    ---        ---          ---        ---    ---
  16 MB        0 B          0 B        120    Untagged
    ---        ---          ---        ---    ---
  16 MB        0 B          0 B        120    TOTAL

Auxiliary data:
    phys_footprint: 16 MB
    phys_footprint_peak: 22 MB
`;

describe("native sampler", () => {
  it("detects Waylode.app/Contents/MacOS/waylode and keeps app, helpers, and hosted apart", () => {
    expect(APP_SUFFIX).toBe("/Waylode.app/Contents/MacOS/waylode");
    const rows = parsePs(PS);
    expect(findApp(rows)).toBe(21385);
    const tree = sampleTree(rows, 21385);
    expect(tree).toEqual({
      app: { rssKib: 171344, cpu: 1.5 },
      // Bundled binaries count as Waylode's own, wherever they sit in the tree.
      helpers: { processes: 2, rssKib: 23000, cpu: 0.2 },
      // An agent CLI in a terminal tab is the user's work, not Waylode's.
      hosted: { processes: 2, rssKib: 619408, cpu: 0.1 },
    });
  });

  it("reports an exited app as no sample, not as zero memory", () => {
    expect(sampleTree(parsePs(PS), 99999)).toBeNull();
  });

  it("attributes WKWebView XPC processes via launchctl and footprint-summary", () => {
    const rows = parsePs(PS);
    expect(launchctlOwnedBy("originator = 21385\nbundle id = com.apple.WebKit.WebContent", 21385)).toBe(true);
    expect(launchctlOwnedBy("originator = 99999\nbundle id = com.apple.Safari", 21385)).toBe(false);

    const webkit = attributeWebKitXpc(rows, 21385, {
      platform: "darwin",
      runLaunchctl: (pid) => {
        if (pid === 50000 || pid === 50001) return "originator = 21385\n";
        return "originator = 77777\n";
      },
      runFootprint: (pid) => (pid === 50000 ? FOOTPRINT_WEBCONTENT : FOOTPRINT_NETWORKING),
    });

    expect(webkit).toEqual({
      status: "measured",
      processes: 2,
      pids: [50000, 50001],
      rssKib: 448000,
      cpu: 3.4,
      physFootprintBytes: 176 * 1024 * 1024,
      physFootprintPeakBytes: 232 * 1024 * 1024,
      webkitMallocDirtyBytes: 120 * 1024 * 1024,
      webkitMallocReclaimableBytes: 24 * 1024 * 1024,
    });

    const summary = summarize([
      {
        t: 0,
        app: { rssKib: 100 * 1024, cpu: 1 },
        helpers: { processes: 2, rssKib: 20 * 1024, cpu: 0.2 },
        webkit,
      },
    ]);
    expect(summary.webkitAttribution).toMatchObject({
      status: "measured",
      lastPhysFootprintMib: 176,
      lastWebkitMallocDirtyMib: 120,
    });
    expect(summary.totalAttributedRssMib).toMatchObject({
      first: 100 + 20 + 448000 / 1024,
    });
    expect(summary.notMeasured).toBeUndefined();
  });

  it("never treats missing WKWebView attribution as zero", () => {
    const rows = parsePs(PS);
    const unavailable = attributeWebKitXpc(rows, 21385, {
      platform: "darwin",
      runLaunchctl: () => {
        throw new Error("permission denied");
      },
    });
    expect(unavailable.status).toBe("unavailable");

    const linux = attributeWebKitXpc(rows, 21385, { platform: "linux" });
    expect(linux.status).toBe("unavailable");

    const hour = 3_600_000;
    const at = (h: number, mib: number) => ({
      t: h * hour,
      app: { rssKib: mib * 1024, cpu: 1 },
      webkit: unavailable,
    });
    const summary = summarize([at(0, 100), at(1, 110), at(2, 120), at(3, 130)]);
    expect(summary).toMatchObject({
      samples: 4,
      hours: 3,
      appRssMib: { first: 100, last: 130, min: 100, max: 130 },
      appCpuMean: 1,
      webkitAttribution: { status: "unavailable", measuredSamples: 0 },
    });
    expect(summary.appRssSlopeMibPerHour).toBeCloseTo(10);
    expect(summary.notMeasured).toMatch(/WKWebView/);
    expect(summarize([])).toEqual({ samples: 0 });
  });
});
