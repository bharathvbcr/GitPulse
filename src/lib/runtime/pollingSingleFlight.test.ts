import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

function readLib(relPath: string): string {
  return readFileSync(new URL(`../${relPath}`, import.meta.url), "utf8");
}

describe("single-flight polling and out-of-order response guards across polling call sites", () => {
  it("TerminalPanel.svelte returns promises to createAdaptiveTimer and guards both peers and collision polls", () => {
    const source = readLib("components/TerminalPanel.svelte");

    // Agent peers poll: returns `load` directly (no `void load()` inside timer), shares inFlight, and checks sequence.
    expect(source).not.toContain("createAdaptiveTimer(() => void load(), 30_000)");
    expect(source).toContain("const stopEvery = createAdaptiveTimer(load, 30_000);");
    const peersBlockStart = source.indexOf("fetchAgentPeers(path)");
    const peersBlock = source.slice(peersBlockStart - 300, peersBlockStart + 700);
    expect(peersBlock).toContain("if (inFlight) return inFlight;");
    expect(peersBlock).toContain("const seq = ++requestSeq;");
    expect(peersBlock).toContain("if (cancelled || seq !== requestSeq) return;");

    // Collision risk poll: returns `getCollisionRisk` promise chain, shares inFlight, and checks sequence.
    const collisionStart = source.indexOf("getCollisionRisk(here)");
    const collisionBlock = source.slice(collisionStart - 300, collisionStart + 600);
    expect(collisionBlock).not.toContain("void getCollisionRisk(here)");
    expect(collisionBlock).toContain("if (inFlight) return inFlight;");
    expect(collisionBlock).toContain("const seq = ++requestSeq;");
    expect(collisionBlock).toContain("if (!cancelled && seq === requestSeq) collisionSummary = risk;");
    expect(collisionBlock).toContain("createAdaptiveTimer(poll, 15_000)");
  });

  it("HostLoadLeases.svelte returns refresh() to createAdaptiveTimer and ignores stale/post-destroy responses", () => {
    const source = readLib("components/health/HostLoadLeases.svelte");
    expect(source).not.toContain("createAdaptiveTimer(() => void refresh(), REFRESH_MS)");
    expect(source).toContain("createAdaptiveTimer(() => refresh(), REFRESH_MS)");
    expect(source).toContain("const seq = ++refreshSeq;");
    expect(source).toContain("if (destroyed || seq !== refreshSeq) return;");
    expect(source).toContain("destroyed = true;");
  });

  it("hostRelief.ts returns loadHostRelief promise chain to createAdaptiveTimer with single-flight and sequence check", () => {
    const source = readLib("health/hostRelief.ts");
    const storeBlock = source.slice(source.indexOf("export const hostRelief"));
    expect(storeBlock).not.toContain("void loadHostRelief()");
    expect(storeBlock).toContain("if (inFlight) return inFlight;");
    expect(storeBlock).toContain("const seq = ++readSeq;");
    expect(storeBlock).toContain("if (live && seq === readSeq) set(outcome);");
    expect(storeBlock).toContain("createAdaptiveTimer(read, HOST_RELIEF_POLL_MS)");
  });

  it("TaskVerification.svelte returns refresh() when running and guards against stale responses", () => {
    const source = readLib("components/TaskVerification.svelte");
    expect(source).not.toContain('if (verification?.state === "running") void refresh();');
    expect(source).toContain('if (verification?.state === "running") return refresh();');
    expect(source).toContain("const seq = ++refreshSeq;");
    expect(source).toContain("if (targetTask === taskId && seq === refreshSeq)");
  });

  it("AwakeSettings.svelte returns refreshStatusAndApps() when active and guards refreshAll + refreshStatusAndApps with monotonic sequence", () => {
    const source = readLib("components/AwakeSettings.svelte");
    expect(source).not.toContain("if (snapshot?.active) void refreshStatusAndApps();");
    expect(source).toContain("if (snapshot?.active) return refreshStatusAndApps();");

    const refreshAllBlock = source.slice(
      source.indexOf("async function refreshAll()"),
      source.indexOf("async function refreshStatusAndApps()"),
    );
    expect(refreshAllBlock).toContain("const seq = ++statusRefreshSeq;");
    expect(refreshAllBlock).toContain("if (seq !== statusRefreshSeq) return;");

    const refreshStatusBlock = source.slice(
      source.indexOf("async function refreshStatusAndApps()"),
      source.indexOf("async function refreshSetupOnly()"),
    );
    expect(refreshStatusBlock).toContain("const seq = ++statusRefreshSeq;");
    expect(refreshStatusBlock).toContain("if (seq !== statusRefreshSeq) return;");
  });
});
