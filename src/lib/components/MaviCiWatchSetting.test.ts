// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { featureStore } from "../features/featureStore";

const { default: MaviCiWatchSetting } = await import("./MaviCiWatchSetting.svelte");

const source = readFileSync(new URL("./MaviCiWatchSetting.svelte", import.meta.url), "utf8");
const view = (disabled: string[]) => ({ disabled, managed: [], unreadable: false, error: null, knownBackground: [] });
const body = () => render(MaviCiWatchSetting, { props: { active: false } }).body.replace(/\s+/g, " ");

describe("MaviCiWatchSetting", () => {
  afterEach(() => featureStore.hydrate(view([])));

  it("compiles without warnings, reads only an explicit true as on, and saves only its own field", () => {
    const { warnings } = compile(source, { generate: "client", filename: "MaviCiWatchSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view?.config?.ci_watch?.mavi_branches === true");
    expect(source).toContain("ci_watch: { ...base.ci_watch, mavi_branches: next } }, base)");
  });

  it("is off until the settings are read and says GitHub is asked", () => {
    expect(body()).toContain('aria-checked="false"');
    expect(body()).toContain("disabled");
    expect(body()).toContain("Off by default. On, Waylode asks GitHub through your gh sign-in");
    expect(body()).not.toContain("turned off in Features");
  });

  it("says when CI watching itself is off", () => {
    featureStore.hydrate(view(["bg:ci-watch"]));
    expect(body()).toContain("CI watching is turned off in Features");
  });
});
