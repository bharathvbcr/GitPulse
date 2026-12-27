// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { matchSettings } from "../ui/settingsCatalog";
import ManviPrReviewSetting from "./ManviPrReviewSetting.svelte";

const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");

describe("ManviPrReviewSetting", () => {
  it("is off until read as on, says what it costs, and writes only its own key", () => {
    const { body } = render(ManviPrReviewSetting, { props: { active: true } });
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("Off by default.");
    expect(body).toContain("asks Manvi to stop at $0.50");
    const source = read("./ManviPrReviewSetting.svelte");
    expect(source).toContain("checked={view?.config?.manvi_pr_review === true}");
    expect(source).toContain("saveToolConfig({ ...base, manvi_pr_review: next }, base)");
  });

  it("is in Settings and found by a search", () => {
    expect(read("./SettingsModal.svelte")).toContain('data-setting="manvi-pr-review"');
    expect(matchSettings("review pull requests with manvi").settings).toContain("manvi-pr-review");
  });
});
