import { describe, expect, it, beforeEach } from "vitest";
import { render } from "svelte/server";
import CommitFilterDrawer from "./CommitFilterDrawer.svelte";
import { filterStore } from "../stores/filterStore";

describe("CommitFilterDrawer", () => {
  beforeEach(() => {
    filterStore.clear();
  });

  it("renders nothing when collapsed and no filters are active", () => {
    const { body } = render(CommitFilterDrawer, { props: { open: false } });
    expect(body).not.toContain("data-filter-drawer");
    expect(body).not.toContain("data-active-filter-chips");
  });

  it("renders all facet controls when expanded", () => {
    const { body } = render(CommitFilterDrawer, { props: { open: true } });
    expect(body).toContain("data-filter-drawer");
    expect(body).toContain('aria-label="Start date"');
    expect(body).toContain('aria-label="End date"');
    expect(body).toContain("14d");
    expect(body).toContain("First-parent");
    expect(body).toContain("No merges");
    expect(body).toContain("Merges only");
    expect(body).toContain("Full message");
    expect(body).toContain("Diff (-S)");
    expect(body).toContain("Diff regex (-G)");
    expect(body).toContain('aria-label="Signature status"');
    expect(body).toContain('aria-label="Add author filter"');
    expect(body).toContain('aria-label="Add path filter"');
  });

  it("shows active facet chips and Reset all when collapsed", () => {
    filterStore.setDateRange("2026-09-01", "2026-09-14");
    filterStore.setTopology("noMerges");
    filterStore.addAuthor("Ada Lovelace");
    filterStore.addPath("src/my folder");

    const { body } = render(CommitFilterDrawer, { props: { open: false } });
    expect(body).not.toContain("data-filter-drawer");
    expect(body).toContain("data-active-filter-chips");
    expect(body).toContain("Date: 2026-09-01 → 2026-09-14");
    expect(body).toContain("Topology: No merges");
    expect(body).toContain("Author: Ada Lovelace");
    expect(body).toContain("Path: src/my folder");
    expect(body).toContain("Reset all");
  });

  it("renders inline validation errors for malformed regex and inverted dates", () => {
    filterStore.setText("[unclosed");
    filterStore.setRegex(true);
    filterStore.setDateRange("2026-09-20", "2026-09-10");

    const { body } = render(CommitFilterDrawer, { props: { open: true } });
    expect(body).toContain("Invalid regular expression");
    expect(body).toContain("End date must be on or after the start date.");
  });
});
