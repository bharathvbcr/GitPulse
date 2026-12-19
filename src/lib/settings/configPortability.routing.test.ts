// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { parseWaylodeConfig } from "./configPortability";

describe("importing notification mutes", () => {
  it("keeps only non-blank string lanes and repositories from an imported config", () => {
    const parsed = parseWaylodeConfig({
      version: 1,
      notifications: {
        routing: {
          focusDnd: true,
          allowBlockingInFocus: false,
          mutedRepos: ["/work/app", "  ", 4],
          mutedLanes: ["lane-1", "", null, "  ", "lane-2"],
        },
      },
    });
    expect(parsed.notifications.routing).toEqual({
      focusDnd: true,
      allowBlockingInFocus: false,
      mutedRepos: ["/work/app"],
      mutedLanes: ["lane-1", "lane-2"],
    });
  });
});
