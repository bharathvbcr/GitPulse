// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { policyStatus } from "../enterprise/testStatus";
import { matchSettings } from "../ui/settingsCatalog";
import ManviPrReviewSetting from "./ManviPrReviewSetting.svelte";

const native = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({ invoke: native }));
vi.mock("../platform", async (load) => ({ ...(await load<object>()), isTauri: () => true }));
const { loadEnterprisePolicy, resetEnterprisePolicyStore } = await import("../stores/enterprisePolicyStore");

afterEach(() => resetEnterprisePolicyStore());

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

  it("shows as managed only when a policy locks it", async () => {
    const shown = async (...paths: string[]) => {
      const locked_settings = paths.map((path) => ({ path, label: path, value: "false" }));
      native.mockResolvedValueOnce(policyStatus({ state: "managed", path: "/p", locked_settings }));
      await loadEnterprisePolicy();
      return render(ManviPrReviewSetting, { props: { active: true } }).body;
    };
    expect(await shown("cursor_command_gate")).not.toContain("your organization");
    expect(await shown("manvi_pr_review")).toContain("Turned off by your organization.");
    expect(read("./ManviPrReviewSetting.svelte")).toContain('disabled={busy || !view || managed !== ""}');
  });

  it("is in Settings and found by a search", () => {
    expect(read("./SettingsModal.svelte")).toContain('data-setting="manvi-pr-review"');
    expect(matchSettings("review pull requests with manvi").settings).toContain("manvi-pr-review");
  });
});
