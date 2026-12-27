// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  announceAssertive,
  announcePolite,
  announcerStore,
  clearAnnouncements,
} from "./announcer";

describe("screen reader announcer service", () => {
  beforeEach(() => {
    clearAnnouncements();
  });

  it("records polite and assertive announcements independently", () => {
    announcePolite("Staged src/main.ts");
    expect(get(announcerStore).polite.message).toBe("Staged src/main.ts");
    expect(get(announcerStore).assertive.message).toBe("");

    announceAssertive("Commit blocked by secret scanner");
    expect(get(announcerStore).assertive.message).toBe("Commit blocked by secret scanner");
    expect(get(announcerStore).polite.message).toBe("Staged src/main.ts");
  });

  it("increments sequence numbers on consecutive identical messages so AT re-announces them", () => {
    announcePolite("Staged app.ts");
    const firstSeq = get(announcerStore).polite.seq;
    announcePolite("Staged app.ts");
    const secondSeq = get(announcerStore).polite.seq;
    expect(secondSeq).toBeGreaterThan(firstSeq);
  });

  it("ignores blank or whitespace-only announcements", () => {
    announcePolite("   ");
    announceAssertive("");
    expect(get(announcerStore).polite.message).toBe("");
    expect(get(announcerStore).assertive.message).toBe("");
  });
});
