// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pins the repository strip's layout in a corpus the native strip also runs
 * (`crates/waylode-gpui-views/tests/repo_tabs_parity.rs`). After an intended
 * change here, rewrite the corpus and run the other half:
 *
 *   UPDATE_REPO_TABS_PARITY=1 bunx vitest run src/lib/repos/repoTabsParityFixtures.test.ts
 *   cargo test --manifest-path crates/waylode-gpui-views/Cargo.toml --test repo_tabs_parity
 *
 * Left out, because the native half differs: Unicode NFC, which it expects names
 * to be in already, and a group name whose 40-unit cut lands inside a character,
 * where this code keeps half of it and Rust text cannot.
 */

import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import type { OpenRepoTab } from "../stores/repoStore";
import { disambiguateLabels, identityKey, normalizeRepoPath } from "./paths";
import { checkoutName, familyFromCommonDir, familyLabels } from "./repoFamily";
import { logoInitials, monogramColor, rankLogoCandidates } from "./repoLogo";
import { activationStops, moveUnit, moveUnitToEdge, planDrop, type StripUnit } from "./stripNav";
import { computeTabLayout, normalizeGroupName } from "./tabGroups";

const CORPUS = fileURLToPath(
  new URL("../../../crates/waylode-gpui-views/fixtures/repo-tabs-parity-fixtures.json", import.meta.url),
);

interface TabInput {
  id: string;
  path: string;
  label: string;
  group: string | null;
  family: string | null;
  familyRoot: string | null;
  pinned: boolean;
  active: boolean;
  dirty: boolean;
  conflicts: number;
  terminals: number;
}

interface StripInput {
  tabs: TabInput[];
  collapsed: string[];
  inactiveCollapsed: string[];
  expandedGroups: string[];
  collapseInactive: boolean;
  keepActiveShells: boolean;
  stacking: boolean;
  expandedStacks: string[];
  lastUsed: [string, string][];
  caseInsensitive: boolean;
}

/** Same sequence on every run, so the corpus is stable. */
function random(seed: number): () => number {
  let state = Math.imul(seed, 0x9e3779b1) >>> 0;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

const GROUPS = ["work", " work ", "side", "", "bad\u0007name", "\u{1F600}".repeat(30), `${"x".repeat(39)} tail`];
const FAMILIES: [string, string][] = [
  ["/code/api/.git", "/code/api"],
  ["/other/api/.git", "/other/api"],
  ["/srv/Bare.git", "/srv/Bare.git"],
  ["/code/web/.git", "/Code/Web/"],
];

function randomStrip(seed: number): StripInput {
  const next = random(seed);
  const chance = (p: number) => next() < p;
  const pick = <T>(from: readonly T[]): T => from[Math.floor(next() * from.length)];
  const some = <T>(from: readonly T[], p: number) => from.filter(() => chance(p));
  const count = Math.floor(next() * 11);
  const active = Math.floor(next() * (count + 1));
  const tabs = Array.from({ length: count }, (_, i): TabInput => {
    const family = chance(0.7) ? pick(chance(0.7) ? FAMILIES.slice(0, 2) : FAMILIES) : null;
    const primary = family !== null && chance(0.3);
    return {
      id: `t${i}`,
      path: primary ? family[1] : `/wt/${i}/repo`,
      label: `label ${i}`,
      group: chance(0.6) ? pick(GROUPS) : null,
      family: family?.[0] ?? null,
      familyRoot: family && chance(0.9) ? family[1] : null,
      pinned: chance(0.15),
      active: i === active,
      dirty: chance(0.3),
      conflicts: chance(0.2) ? 1 + Math.floor(next() * 4) : 0,
      terminals: chance(0.3) ? 1 + Math.floor(next() * 3) : 0,
    };
  });
  const names = ["work", "side", "\u{1F600}".repeat(20), "x".repeat(39)];
  const keys = names.concat("").flatMap((group) => FAMILIES.map(([family]) => `${group}\u0001${family}`));
  return {
    tabs,
    collapsed: some(GROUPS, 0.25),
    inactiveCollapsed: some(names, 0.25),
    expandedGroups: some(names, 0.25),
    collapseInactive: chance(0.3),
    keepActiveShells: chance(0.5),
    stacking: chance(0.8),
    expandedStacks: some(keys, 0.5),
    lastUsed: tabs.filter((tab) => tab.family && chance(0.3)).map((tab) => [tab.family as string, tab.id]),
    caseInsensitive: chance(0.5),
  };
}

function layoutOf(input: StripInput, moving: boolean) {
  const identity = (path: string) => identityKey(path, { caseInsensitive: input.caseInsensitive });
  const tabs = input.tabs.map((tab): OpenRepoTab => ({
    id: tab.id,
    path: tab.path,
    name: tab.label,
    label: tab.label,
    pinned: tab.pinned,
    group: tab.group,
    family: tab.family,
    familyRoot: tab.familyRoot,
    isActive: tab.active,
    isBare: false,
    isDirty: tab.dirty,
    isLoading: false,
    error: null,
    currentBranch: null,
    conflictedCount: tab.conflicts,
    changedCount: 0,
  }));
  // Counted per path by the app; the corpus gives one path to one tab's count.
  const terminals = new Map(input.tabs.map((tab) => [tab.path, tab.terminals]));
  const layout = computeTabLayout(
    tabs,
    input.collapsed,
    terminals,
    [],
    {
      enabled: input.stacking,
      expanded: input.expandedStacks,
      lastUsed: new Map(input.lastUsed),
      identity,
    },
    {
      collapseInactive: input.collapseInactive,
      collapsedInactiveGroups: input.inactiveCollapsed,
      expandedGroups: input.expandedGroups,
      keepActiveShells: input.keepActiveShells,
    },
  );
  const items = layout.visibleItems.map((item) => {
    if (item.kind === "tab") return { tab: item.id, stack: item.stack };
    if (item.kind === "stack-header") {
      const name = checkoutName(item.current.path, item.current.label, item.root, identity);
      return {
        stack: item.key,
        root: item.root,
        label: item.label,
        members: item.tabIds,
        current: item.current.id,
        name: name.name,
        primary: name.primary,
        expanded: item.isExpanded,
        active: item.hasActiveTab,
        dirty: item.isDirty,
        conflicts: item.conflictedCount,
        terminals: item.terminalCount,
      };
    }
    return {
      group: item.group,
      count: item.tabCount,
      collapsed: item.isCollapsed,
      active: item.hasActiveTab,
      dirty: item.isDirty,
      conflicts: item.conflictedCount,
      terminals: item.terminalCount,
      inactiveHidden: item.collapsedInactiveCount,
      pinned: item.pinnedCount,
      hidesActive: item.hidesActiveTab,
    };
  });
  // Every unit moved each way, and dropped on both halves of every other one.
  const units = [...layout.stacks.map((stack): StripUnit => ({ kind: "stack", key: stack.key })), ...input.tabs.map((tab): StripUnit => ({ kind: "tab", id: tab.id }))];
  const name = (unit: StripUnit) => (unit.kind === "tab" ? ["tab", unit.id] : ["stack", unit.key]);
  const moves = units.map((unit) => ({
    unit: name(unit),
    left: moveUnit(layout, unit, -1),
    right: moveUnit(layout, unit, 1),
    start: moveUnitToEdge(layout, unit, "start"),
    end: moveUnitToEdge(layout, unit, "end"),
  }));
  const drops = units.flatMap((source) =>
    units.flatMap((target) =>
      [true, false].flatMap((before) => {
        const plan = planDrop(layout, source, target, before);
        return plan ? [{ source: name(source), target: name(target), before, order: plan.order, regroups: plan.group !== undefined, group: plan.group ?? null }] : [];
      }),
    ),
  );
  return { items, order: layout.order, stops: activationStops(layout), ...(moving ? { moves, drops } : {}) };
}

/** Two tabs at one path would share a terminal count, which the native half keeps per tab. */
function onePathEach(input: StripInput): StripInput {
  const seen = new Set<string>();
  const tabs = input.tabs.filter((tab) => !seen.has(tab.path) && seen.add(tab.path));
  return { ...input, tabs };
}

const PATHS = [
  "", " ", "/", "//", "///", ".", "..", "./", "/.", "/..", "/a", "/a/", "/a//b///", "a/./b", "a/../b", "a/../../b",
  "/a/../../b", "C:\\Users\\x\\", "C:/..", "c:/a/../..", "//server/share/..", "//server/share/x/..", "///x", "\\\\s\\t\\u",
  "/a\u0001b", "\uFEFF/a ", "/é/Ü", "CD:/..",
];
const LABEL_SETS = [
  ["/a/x", "/b/x", "/c/y"],
  ["/a/r/x", "/b/r/x", "/b/x"],
  ["/x", "/a/x"],
  ["/a/x", "/a/x/", "/b/x"],
  ["/a/b/c/x", "/d/b/c/x", "/e/c/x", "/x"],
  ["/srv/api.git", "/code/api.git", "/one.GIT", "/.git"],
];
const COMMON_DIRS = ["/code/Api/.git", "/code/api/.GIT/", "/srv/bare.git", "/.git", ".git", "C:\\r\\.git", "//s/t/.git", "", "/x/.git/worktrees/y"];

const NAMES = ["GitPulse", "dev-council", "a", "", "...", "my_repo.git", "x.GIT", "HTTPServer", "v2Api", "éCole", "東京 tool", "one two three", "-lead", "a--b", ".git"];
const LOGO_DIRS = ["", "assets/", "docs/img/", "src-tauri/icons/", "packages/a/assets/", "node_modules/x/", "tests/", "a/b/c/", ".idea/", "App.xcassets/AppIcon.appiconset/", "Public/"];
const LOGO_FILES = [
  "logo.svg", "Logo.PNG", "logo-dark.svg", "logo_192.png", "my-logo.webp", "logotype.png", "applogo.jpg", "icon.png", "app-icon.png", "icon-64.ico", "128x128.png",
  "128x128@2x.png", "favicon.ico", "apple-touch-icon.png", "android-chrome-512x512.png", "acme-mark.svg", "ic_launcher.png", "ic_launcher_round.webp", "ic_launcher_foreground.png",
  "Square150x150Logo.png", "StoreLogo.png", "logo-banner.png", "screenshot.png", "logo", ".svg", "logo.txt", "logo-16.png", "logo-1024.png", "icon@2x.png", "hero.png",
];

function buildCorpus() {
  const listing = LOGO_DIRS.flatMap((dir) => LOGO_FILES.map((file) => dir + file));
  return {
    names: NAMES.map((name) => [name, logoInitials(name), monogramColor(name, null)]),
    logos: [
      ...listing.map((path) => ({ paths: [path], ranked: rankLogoCandidates([path], 4) })),
      { paths: listing, ranked: rankLogoCandidates(listing, listing.length) },
      { paths: ["b\\logo.png", "logo.png", "a/logo.png", "x".repeat(1100) + "/logo.png"], ranked: rankLogoCandidates(["b\\logo.png", "logo.png", "a/logo.png", "x".repeat(1100) + "/logo.png"], 4) },
    ],
    paths: PATHS.map((path) => [path, normalizeRepoPath(path)]),
    groups: [...GROUPS, "\uFEFFa\u00a0"].map((name) => [name, normalizeGroupName(name)]),
    labels: LABEL_SETS.map((paths) => ({
      paths,
      tabs: Object.fromEntries(disambiguateLabels(paths)),
      families: Object.fromEntries(familyLabels(paths)),
    })),
    families: COMMON_DIRS.flatMap((dir) =>
      [true, false].map((caseInsensitive) => {
        const family = familyFromCommonDir(dir, { caseInsensitive });
        return [dir, caseInsensitive, family && [family.key, family.root]];
      }),
    ),
    strips: Array.from({ length: 300 }, (_, seed) => {
      const input = onePathEach(randomStrip(seed + 1));
      return { input, expected: layoutOf(input, seed % 6 === 0) };
    }),
  };
}

describe("the corpus the native repository strip runs", () => {
  const corpus = JSON.parse(JSON.stringify(buildCorpus())) as ReturnType<typeof buildCorpus>;
  if (process.env.UPDATE_REPO_TABS_PARITY) writeFileSync(CORPUS, `${JSON.stringify(corpus)}\n`);
  const stored = JSON.parse(readFileSync(CORPUS, "utf8")) as ReturnType<typeof buildCorpus>;

  it("is what this code answers", () => {
    expect(stored).toEqual(corpus);
  });

  it("covers every kind of item", () => {
    const items = corpus.strips.flatMap((strip) => strip.expected.items);
    const count = (test: (item: (typeof items)[number]) => unknown) => items.filter(test).length;
    expect(count((item) => "group" in item && item.collapsed && item.hidesActive)).toBeGreaterThan(5);
    expect(count((item) => "group" in item && (item.inactiveHidden ?? 0) > 0)).toBeGreaterThan(5);
    expect(count((item) => "members" in item && item.expanded)).toBeGreaterThan(20);
    expect(count((item) => "members" in item && !item.expanded)).toBeGreaterThan(20);
  });
});
