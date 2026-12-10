import { describe, it, expect, beforeEach } from "vitest";
import { get } from "svelte/store";
import { densityStore } from "../densityStore";

describe("densityStore", () => {
  beforeEach(() => {
    densityStore.setDensity("comfortable");
  });

  it("exposes three-step density values directly", () => {
    expect(get(densityStore)).toBe("comfortable");
    densityStore.setDensity("compact");
    expect(get(densityStore)).toBe("compact");
    densityStore.setDensity("spacious");
    expect(get(densityStore)).toBe("spacious");
  });

  it("cycles cleanly through compact -> comfortable -> spacious -> compact", () => {
    densityStore.setDensity("compact");
    expect(get(densityStore)).toBe("compact");
    densityStore.toggle();
    expect(get(densityStore)).toBe("comfortable");
    densityStore.toggle();
    expect(get(densityStore)).toBe("spacious");
    densityStore.toggle();
    expect(get(densityStore)).toBe("compact");
  });
});
