import { describe, expect, it } from "vitest";
import {
  DEFAULT_TRACKER_SETTINGS,
  TRACKER_SETTINGS_STORAGE_KEY,
  loadTrackerSettings,
  normalizeTrackerSettings,
  saveTrackerSettings,
} from "./trackerSettings";

function createMemoryStorage() {
  const data = new Map<string, string>();
  return {
    data,
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => {
      data.set(key, value);
    },
  };
}

describe("forge/trackerSettings", () => {
  it("returns clean defaults with no hardcoded Jira site URL when storage is empty", () => {
    const storage = createMemoryStorage();
    const loaded = loadTrackerSettings(storage);
    expect(loaded).toEqual(DEFAULT_TRACKER_SETTINGS);
    expect(loaded.jiraBaseUrl).toBe("");
    expect(loaded.jiraBaseUrl).not.toContain("acme.atlassian.net");
  });

  it("persists and restores non-secret Linear and Jira settings", () => {
    const storage = createMemoryStorage();
    saveTrackerSettings(
      {
        trackerKind: "jira",
        linearTeamKey: "ENG",
        jiraBaseUrl: "https://team.atlassian.net",
        jiraJql: "project = WAY ORDER BY updated DESC",
        jiraEmail: "ada@team.example",
        fetchLimit: 35,
      },
      storage,
    );

    const restored = loadTrackerSettings(storage);
    expect(restored).toEqual({
      trackerKind: "jira",
      linearTeamKey: "ENG",
      jiraBaseUrl: "https://team.atlassian.net",
      jiraJql: "project = WAY ORDER BY updated DESC",
      jiraEmail: "ada@team.example",
      fetchLimit: 35,
    });
  });

  it("clamps fetchLimit to 1..50 and strips any unexpected or secret keys", () => {
    const storage = createMemoryStorage();
    saveTrackerSettings(
      {
        trackerKind: "linear",
        linearTeamKey: "CORE",
        jiraBaseUrl: "",
        jiraJql: "ORDER BY updated DESC",
        jiraEmail: "",
        fetchLimit: 999,
        ...({ token: "lin_api_secret", apiKey: "jira_secret" } as Record<string, unknown>),
      },
      storage,
    );

    const raw = storage.data.get(TRACKER_SETTINGS_STORAGE_KEY) ?? "";
    expect(raw).not.toContain("lin_api_secret");
    expect(raw).not.toContain("jira_secret");
    expect(loadTrackerSettings(storage).fetchLimit).toBe(50);

    expect(normalizeTrackerSettings({ fetchLimit: 0 }).fetchLimit).toBe(1);
    expect(normalizeTrackerSettings({ fetchLimit: Number.NaN }).fetchLimit).toBe(20);
  });

  it("handles corrupt JSON and throwing storage safely", () => {
    const corrupt = createMemoryStorage();
    corrupt.data.set(TRACKER_SETTINGS_STORAGE_KEY, "{not-json");
    expect(loadTrackerSettings(corrupt)).toEqual(DEFAULT_TRACKER_SETTINGS);

    const throwing = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("quota");
      },
    };
    expect(loadTrackerSettings(throwing)).toEqual(DEFAULT_TRACKER_SETTINGS);
    expect(() => saveTrackerSettings({ ...DEFAULT_TRACKER_SETTINGS }, throwing)).not.toThrow();
    expect(loadTrackerSettings(null)).toEqual(DEFAULT_TRACKER_SETTINGS);
  });
});
