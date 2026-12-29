// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { textOf } from "../../__tests__/markupText";
import { missingFirst, runtimeDepState, type RuntimeDepStatus } from "../../tools/onboardingPreflight";
import { onboardingStore } from "../../tools/onboardingStore";
import OtherTools from "./OtherTools.svelte";

const row = (over: Partial<RuntimeDepStatus>): RuntimeDepStatus => ({
  id: "git",
  label: "Git",
  purpose: "Everything.",
  found: false,
  satisfies: false,
  path: null,
  version: null,
  note: null,
  plan: { command: "brew install git", runnable: true, manual_reason: null },
  ...over,
});
const copyOnly = row({
  id: "go",
  label: "Go",
  plan: { command: "sudo apt-get install -y golang-go", runnable: false, manual_reason: "Needs administrator rights." },
});
const body = () => render(OtherTools).body;
const idle = { dep: null, active: false, line: null, message: null, failed: false } as const;

beforeEach(() => {
  onboardingStore.runtimeDeps.set(null);
  onboardingStore.runtimeDepsLoading.set(false);
  onboardingStore.runtimeDepsError.set(null);
  onboardingStore.runtimeInstall.set(idle);
  onboardingStore.installing.set(null);
});

describe("OtherTools", () => {
  it("starts closed, with nothing looked for until it is opened", () => {
    expect(body()).toMatch(/<details(?![^>]*\sopen)[^>]*>/);
    const source = readFileSync(new URL("./OtherTools.svelte", import.meta.url), "utf8");
    // The two callers: opening the list, and the button that checks again.
    expect(source.match(/loadRuntimeDeps\(\)/g)).toHaveLength(2);
    expect(source).toContain("if (event.currentTarget.open && !$runtimeDeps) void loadRuntimeDeps();");
    expect(source).not.toMatch(/onMount|\$effect/);
  });

  it("offers Install only for a command the backend may run", () => {
    onboardingStore.runtimeDeps.set({ dependencies: [row({}), copyOnly] });
    const html = body();
    expect(html).toContain('aria-label="Install Git"');
    expect(html).toContain('aria-label="Copy the command for Go"');
    expect(html).not.toContain('aria-label="Install Go"');
    expect(textOf(html)).toContain("Needs administrator rights.");
  });

  it("offers nothing to install for a program that is there, usable or not", () => {
    onboardingStore.runtimeDeps.set({
      dependencies: [
        row({ found: true, satisfies: true, version: "2.50.0" }),
        row({ id: "gh", label: "GitHub CLI", found: true, note: "It didn't start." }),
      ],
    });
    const html = body();
    expect(html).not.toContain("brew install git");
    expect(textOf(html)).toContain("Found · 2.50.0");
    expect(textOf(html)).toContain("Needs attention");
    expect(textOf(html)).toContain("It didn't start.");
  });

  it("shows a running install with a Cancel, and a failure with a Copy", () => {
    onboardingStore.runtimeDeps.set({ dependencies: [row({}), copyOnly] });
    onboardingStore.runtimeInstall.set({ ...idle, dep: "git", active: true, line: "pouring git" });
    expect(textOf(body())).toContain("pouring git");
    expect(textOf(body())).toContain("Cancel");
    expect(body()).toMatch(/aria-label="Install Git"[^>]*disabled/);
    onboardingStore.runtimeInstall.set({ ...idle, dep: "git", message: "no network", failed: true });
    expect(textOf(body())).toContain("no network");
    expect(body()).toContain('aria-label="Copy the message"');
  });

  it("says a failed check failed, with a way to try again", () => {
    onboardingStore.runtimeDepsError.set("The bridge is gone.");
    expect(textOf(body())).toContain("Couldn't check these tools. The bridge is gone.");
    expect(textOf(body())).toContain("Try again");
  });
});

describe("runtime dependency rows", () => {
  it("lists what is missing first and names each state", () => {
    const here = row({ id: "gh", found: true, satisfies: true });
    expect(missingFirst([here, copyOnly]).map((dep) => dep.id)).toEqual(["go", "gh"]);
    expect(runtimeDepState(copyOnly)).toBe("Not found");
    expect(runtimeDepState(here)).toBe("Found");
  });
});
