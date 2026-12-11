import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  activeFacetChips,
  countActiveFacets,
  createDefaultCommitGraphFilter,
  datePresetRange,
  hasActiveCommitFilter,
  normalizeCommitGraphFilterInput,
  serializeCommitGraphFilterKey,
  summarizeStandingFilter,
  validateCommitGraphFilter,
} from "./commitFilter";
import { createFilterStore } from "../stores/filterStore";
import {
  createGraphFetchScheduler,
  graphRequestKey,
  type ScheduledLoad,
} from "./graphFetchScheduler";

describe("commitFilter validation and canonicalization", () => {
  it("returns null input and empty key for default filter", () => {
    const def = createDefaultCommitGraphFilter();
    expect(normalizeCommitGraphFilterInput(def)).toBeNull();
    expect(serializeCommitGraphFilterKey(def)).toBe("");
    expect(countActiveFacets(def)).toBe(0);
    expect(hasActiveCommitFilter(def)).toBe(false);
    expect(activeFacetChips(def)).toEqual([]);
    expect(summarizeStandingFilter(def)).toBeNull();
  });

  it("preserves spaces in authors and paths without quoting or splitting", () => {
    const store = createFilterStore();
    store.addAuthor("Ada Lovelace");
    store.addAuthor("  Ada Lovelace  ");
    store.addPath("src/my components/filter drawer.svelte");
    store.addPath("docs/release notes");

    const state = get(store);
    expect(state.authors).toEqual(["Ada Lovelace"]);
    expect(state.paths).toEqual([
      "src/my components/filter drawer.svelte",
      "docs/release notes",
    ]);

    const input = normalizeCommitGraphFilterInput(state);
    expect(input?.authors).toEqual(["Ada Lovelace"]);
    expect(input?.paths).toEqual([
      "src/my components/filter drawer.svelte",
      "docs/release notes",
    ]);
    expect(countActiveFacets(state)).toBe(3);
  });

  it("validates malformed regular expressions and inverted date ranges", () => {
    const badRegex = validateCommitGraphFilter({
      ...createDefaultCommitGraphFilter(),
      text: "[unclosed",
      regex: true,
    });
    expect(badRegex.valid).toBe(false);
    expect(badRegex.fields.text).toMatch(/Invalid regular expression/);

    const badPickaxeRegex = validateCommitGraphFilter({
      ...createDefaultCommitGraphFilter(),
      text: "(unclosed",
      searchScope: "pickaxeRegex",
    });
    expect(badPickaxeRegex.valid).toBe(false);
    expect(badPickaxeRegex.fields.text).toBeDefined();

    const invertedDates = validateCommitGraphFilter({
      ...createDefaultCommitGraphFilter(),
      dateFrom: "2026-09-20",
      dateTo: "2026-09-10",
    });
    expect(invertedDates.valid).toBe(false);
    expect(invertedDates.fields.dateRange).toMatch(/on or after/);

    const badDate = validateCommitGraphFilter({
      ...createDefaultCommitGraphFilter(),
      dateFrom: "2026-02-30",
    });
    expect(badDate.valid).toBe(false);
    expect(badDate.fields.dateFrom).toBeDefined();

    const valid = validateCommitGraphFilter({
      ...createDefaultCommitGraphFilter(),
      text: "^feat\\(",
      searchScope: "message",
      regex: true,
      dateFrom: "2026-09-01",
      dateTo: "2026-09-14",
    });
    expect(valid.valid).toBe(true);
    expect(valid.fields).toEqual({});
  });

  it("computes local date preset ranges and builds removable chips", () => {
    const fixedNow = new Date(2026, 8, 14, 15, 30, 0); // 2026-09-14 local
    expect(datePresetRange(14, fixedNow)).toEqual({
      dateFrom: "2026-09-01",
      dateTo: "2026-09-14",
    });

    const store = createFilterStore();
    store.setDateRange("2026-09-01", "2026-09-14");
    store.setTopology("noMerges");
    store.setSignature("good");
    store.setSearchScope("pickaxeRegex");
    store.setCaseSensitive(true);
    store.addAuthor("Ada Lovelace");
    store.addPath("src/my dir");

    const chips = activeFacetChips(get(store));
    expect(chips.map((c) => c.label)).toEqual([
      "Date: 2026-09-01 → 2026-09-14",
      "Topology: No merges",
      "Scope: Diff -G",
      "Match case",
      "Signature: Verified",
      "Author: Ada Lovelace",
      "Path: src/my dir",
    ]);

    const summary = summarizeStandingFilter(get(store));
    expect(summary).toContain("Date: 2026-09-01 → 2026-09-14");
    expect(summary).toContain("Topology: No merges");
    expect(summary).toContain("Author: Ada Lovelace");

    // Removing an individual chip updates only that facet.
    store.removeFacetChip(chips.find((c) => c.kind === "topology")!);
    expect(get(store).topology).toBe("all");
    expect(get(store).signature).toBe("good");
  });

  it("includes structured filters in graphRequestKey and graphFetchScheduler", () => {
    const filterA = normalizeCommitGraphFilterInput({
      ...createDefaultCommitGraphFilter(),
      topology: "noMerges",
      authors: ["Ada Lovelace"],
    });
    const filterB = normalizeCommitGraphFilterInput({
      ...createDefaultCommitGraphFilter(),
      topology: "firstParent",
      authors: ["Ada Lovelace"],
    });

    expect(
      graphRequestKey({ path: "/repo", query: "", revision: null, filter: filterA }),
    ).not.toBe(
      graphRequestKey({ path: "/repo", query: "", revision: null, filter: filterB }),
    );

    const loads: ScheduledLoad[] = [];
    let pending: (() => void) | null = null;
    const runPending = () => {
      const fn = pending;
      pending = null;
      fn?.();
    };
    const scheduler = createGraphFetchScheduler({
      load: (req) => loads.push(req),
      setTimeoutFn: (fn) => {
        pending = fn;
        return 1;
      },
      clearTimeoutFn: () => {
        pending = null;
      },
    });

    scheduler.sync({ path: "/repo", query: "", revision: null, filter: filterA });
    runPending();
    expect(loads).toHaveLength(1);
    expect(loads[0]?.filter).toEqual(filterA);

    // Same filter does not re-arm.
    scheduler.sync({ path: "/repo", query: "", revision: null, filter: filterA });
    expect(scheduler.armed).toBe(false);

    // Changed topology re-arms and fires with new filter.
    scheduler.sync({ path: "/repo", query: "", revision: null, filter: filterB });
    expect(scheduler.armed).toBe(true);
    runPending();
    expect(loads).toHaveLength(2);
    expect(loads[1]?.filter).toEqual(filterB);
  });
});
