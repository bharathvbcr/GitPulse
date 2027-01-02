// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { healthDomainRequest, requestHealthDomain, takeHealthDomainRequest } from "./domainRequest";

const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");

describe("health domain request", () => {
  it("hands over the newest request once", () => {
    expect(takeHealthDomainRequest()).toBeNull();
    requestHealthDomain("security");
    requestHealthDomain("agent-host");
    expect(get(healthDomainRequest)).toBe("agent-host");
    expect(takeHealthDomainRequest()).toBe("agent-host");
    expect(takeHealthDomainRequest()).toBeNull();
  });

  it("is made by every control that opens Health for one tab's subject", () => {
    for (const [file, domain] of [
      ["../components/HostLoadSegment.svelte", "agent-host"],
      ["../components/InterruptedAgentsNotice.svelte", "agent-host"],
      ["../boot/postMountBoot.ts", "security"],
    ] as const) {
      const source = read(file);
      const asked = source.indexOf(`requestHealthDomain("${domain}");`);
      expect(asked, file).toBeGreaterThan(-1);
      expect(source.indexOf('setActiveTab("insights", "health")', asked), file).toBeGreaterThan(asked);
    }
  });
});
