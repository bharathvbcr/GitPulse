import { describe, expect, it } from "vitest";
import {
  DEFAULT_DISPLAY_CAP,
  DISPLAY_CAP_OPTIONS,
  formatFilterScope,
  formatShowingBanner,
  isPartiallyLoaded,
  remoteSectionUrl,
  sectionTotalCount,
} from "./displayCap";

describe("displayCap helpers", () => {
  it("exposes the four supported caps with 50 as the default", () => {
    expect(DISPLAY_CAP_OPTIONS).toEqual([50, 100, 250, 500]);
    expect(DEFAULT_DISPLAY_CAP).toBe(50);
  });

  it("prefers the true remote total over the loaded slice length", () => {
    expect(sectionTotalCount(50, 140)).toBe(140);
    expect(sectionTotalCount(50, 1200)).toBe(1200);
    expect(sectionTotalCount(50, null)).toBe(50);
    expect(sectionTotalCount(50, undefined)).toBe(50);
    // Never reports fewer than what is already loaded.
    expect(sectionTotalCount(60, 50)).toBe(60);
  });

  it("detects partial loading from either total > loaded or truncated flag", () => {
    expect(isPartiallyLoaded(50, 140, false)).toBe(true);
    expect(isPartiallyLoaded(50, null, true)).toBe(true);
    expect(isPartiallyLoaded(140, 140, false)).toBe(false);
    expect(isPartiallyLoaded(12, undefined, false)).toBe(false);
  });

  it("formats Showing N of M banners when totals are known and preserves fallback wording when absent", () => {
    expect(formatShowingBanner(50, 140, "pulls")).toBe("Showing 50 of 140 pull requests");
    expect(formatShowingBanner(250, 1200, "issues")).toBe("Showing 250 of 1,200 issues");
    expect(formatShowingBanner(20, 85, "runs")).toBe("Showing 20 of 85 runs");
    expect(formatShowingBanner(50, 64, "releases")).toBe("Showing 50 of 64 releases");

    expect(formatShowingBanner(5, null, "pulls")).toBe("Showing 5 pull requests; more open PRs exist.");
    expect(formatShowingBanner(5, undefined, "issues")).toBe("Showing 5 issues; more open issues exist.");
    expect(formatShowingBanner(15, null, "runs")).toBe("Showing the 15 most recent runs; older runs exist.");
    expect(formatShowingBanner(50, null, "releases")).toBe("Showing 50 releases; more releases exist.");
  });

  it("clarifies client-side search scope when loaded < total", () => {
    expect(formatFilterScope(14, 250, 1200, true)).toBe("14 of 250 loaded (1,200 total)");
    expect(formatFilterScope(3, 50, null, true)).toBe("3 of 50 loaded (more on remote)");
    expect(formatFilterScope(8, 40, 40, false)).toBe("8 of 40");
    expect(formatFilterScope(8, 40, null, false)).toBe("8 of 40");
  });

  it("builds section URLs for GitHub, GitLab, and Bitbucket", () => {
    expect(remoteSectionUrl("https://github.com/acme/app", "pulls")).toBe("https://github.com/acme/app/pulls");
    expect(remoteSectionUrl("https://github.com/acme/app/", "issues")).toBe("https://github.com/acme/app/issues");
    expect(remoteSectionUrl("https://github.com/acme/app", "runs")).toBe("https://github.com/acme/app/actions");
    expect(remoteSectionUrl("https://github.com/acme/app", "releases")).toBe("https://github.com/acme/app/releases");

    expect(remoteSectionUrl("https://gitlab.com/acme/app", "pulls")).toBe("https://gitlab.com/acme/app/-/merge_requests");
    expect(remoteSectionUrl("https://gitlab.com/acme/app", "issues")).toBe("https://gitlab.com/acme/app/-/issues");
    expect(remoteSectionUrl("https://gitlab.com/acme/app", "runs")).toBe("https://gitlab.com/acme/app/-/pipelines");

    expect(remoteSectionUrl("https://bitbucket.org/acme/app", "pulls")).toBe("https://bitbucket.org/acme/app/pull-requests");
    expect(remoteSectionUrl("https://bitbucket.org/acme/app", "runs")).toBe("https://bitbucket.org/acme/app/pipelines");
    expect(remoteSectionUrl("", "pulls")).toBeNull();
  });
});
