import { describe, expect, it } from "vitest";
import { readCachedCapabilities, writeCachedCapabilities } from "./capabilityCache";

class MemoryStorage implements Storage {
  private map = new Map<string, string>();
  get length() {
    return this.map.size;
  }
  clear() {
    this.map.clear();
  }
  getItem(key: string) {
    return this.map.get(key) ?? null;
  }
  key(index: number) {
    return [...this.map.keys()][index] ?? null;
  }
  removeItem(key: string) {
    this.map.delete(key);
  }
  setItem(key: string, value: string) {
    this.map.set(key, value);
  }
}

describe("capabilityCache", () => {
  it("stores and restores sanitized capabilities per normalized repo path", () => {
    const store = new MemoryStorage();
    writeCachedCapabilities(
      "/workspace/GitPulse/",
      {
        slashCommands: ["compact", "review", "compact"],
        skills: ["deep-research"],
        mcpServers: [
          { name: "devmap", status: "connected", source: "project" },
          { name: "sentry", status: "failed" },
        ],
        plugins: [{ name: "superpowers", version: "1.2.0" }],
      },
      store,
    );

    const loaded = readCachedCapabilities("/workspace/GitPulse", store);
    expect(loaded).not.toBeNull();
    expect(loaded?.slashCommands).toEqual(["compact", "review"]);
    expect(loaded?.skills).toEqual(["deep-research"]);
    expect(loaded?.mcpServers).toEqual([
      { name: "devmap", status: "connected", source: "project" },
      { name: "sentry", status: "failed" },
    ]);
    expect(loaded?.plugins).toEqual([{ name: "superpowers", version: "1.2.0" }]);
  });

  it("ignores empty capability snapshots and returns null for unknown repos", () => {
    const store = new MemoryStorage();
    writeCachedCapabilities(
      "/workspace/empty",
      { slashCommands: [], skills: [], mcpServers: [], plugins: [] },
      store,
    );
    expect(readCachedCapabilities("/workspace/empty", store)).toBeNull();
    expect(readCachedCapabilities(null, store)).toBeNull();
  });
});
