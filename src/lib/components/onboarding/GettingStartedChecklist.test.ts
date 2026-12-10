import { describe, expect, it, beforeEach, vi } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";

const { mockRepoStore } = vi.hoisted(() => {
  let value: { currentPath: string | null } = { currentPath: "/tmp/waylode" };
  const subs = new Set<(v: { currentPath: string | null }) => void>();
  return {
    mockRepoStore: {
      subscribe(fn: (v: { currentPath: string | null }) => void) {
        fn(value);
        subs.add(fn);
        return () => subs.delete(fn);
      },
      set(next: { currentPath: string | null }) {
        value = next;
        for (const fn of subs) fn(value);
      },
    },
  };
});

vi.mock("../../stores/repoStore", () => ({
  repoStore: mockRepoStore,
  currentRepoPath: mockRepoStore,
}));

import GettingStartedChecklist from "./GettingStartedChecklist.svelte";
import { interfaceStore } from "../../stores/interfaceStore";
import {
  dismissChecklist,
  markChecklistItem,
  resetChecklist,
  setChecklistCollapsed,
} from "../../tools/gettingStartedStore";

const here = dirname(fileURLToPath(import.meta.url));
const read = (rel: string) => readFileSync(join(here, rel), "utf8");

describe("GettingStartedChecklist", () => {
  beforeEach(() => {
    interfaceStore.reset();
    resetChecklist();
    mockRepoStore.set({ currentPath: "/tmp/waylode" });
  });

  it("renders nothing when no repository is open", () => {
    mockRepoStore.set({ currentPath: null });
    const { body } = render(GettingStartedChecklist);
    expect(body).not.toContain("Getting started");
  });

  it("renders collapsed by default when a repository is open", () => {
    markChecklistItem("openRepo");
    const { body } = render(GettingStartedChecklist);
    expect(body).toContain("Getting started");
    expect(body).toContain("1 of 4");
    expect(body).toContain("Show");
    expect(body).not.toContain("Choose workspace mode");
  });

  it("renders all 4 plain-language items and Hide checklist when expanded", () => {
    markChecklistItem("openRepo");
    setChecklistCollapsed(false);
    const { body } = render(GettingStartedChecklist);
    expect(body).toContain("Getting started");
    expect(body).toContain("1 of 4");
    expect(body).toContain("Open a repository");
    expect(body).toContain("Choose workspace mode");
    expect(body).toContain("Try Command Palette");
    expect(body).toContain("Optional: Code map &amp; agents");
    expect(body).toContain("Hide checklist");
    expect(body).not.toContain("DevMap");
    expect(body).not.toContain("DevCouncil");
  });

  it("renders nothing once dismissed", () => {
    dismissChecklist();
    const { body } = render(GettingStartedChecklist);
    expect(body).not.toContain("Getting started");
  });

  it("is docked in the sidebar footer and App.svelte has no auto-launched overlays", () => {
    const sidebar = read("../Sidebar.svelte");
    expect(sidebar).toContain("loadGettingStartedChecklist");
    expect(sidebar).toContain("!$gettingStartedStore.dismissed");

    const app = read("../../../App.svelte");
    expect(app).not.toContain("<CoachMark");
    expect(app).not.toContain("$showFirstRunCard");
    expect(app).toContain('markChecklistItem("tryPalette")');
    expect(app).toContain('markChecklistItem("openRepo")');
  });
});
