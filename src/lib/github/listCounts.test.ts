import { describe, expect, it } from "vitest";
import {
  CLIENT_PAGE_STEP,
  forgeExternalListUrl,
  formatCountBadge,
  formatSectionCount,
  nextPageLimit,
  remainingPageStep,
  truncationFooterCopy,
} from "./listCounts";

describe("listCounts", () => {
  it("formats exact totals when not truncated and loaded-of-total when truncated", () => {
    expect(formatCountBadge(120, 120, false)).toBe("120");
    expect(formatCountBadge(75, undefined, false)).toBe("75");
    expect(formatCountBadge(75, undefined, undefined)).toBe("75");
    expect(formatCountBadge(75, 75, null)).toBe("75");
    expect(formatCountBadge(200, 640, true)).toBe("200 of 640");
    expect(formatCountBadge(200, undefined, true)).toBe("200+");
    expect(formatCountBadge(200, 200, true)).toBe("200+");
  });

  it("formats section summary phrases", () => {
    expect(formatSectionCount(120, 120, false, "open")).toBe("120 open");
    expect(formatSectionCount(120, undefined, undefined, "open")).toBe("120 open");
    expect(formatSectionCount(200, 640, true, "open")).toBe("200 of 640 open");
  });

  it("steps prefetched items in 50-item client-side increments", () => {
    expect(CLIENT_PAGE_STEP).toBe(50);
    expect(nextPageLimit(50, 120)).toBe(100);
    expect(nextPageLimit(100, 120)).toBe(120);
    expect(nextPageLimit(120, 120)).toBe(120);

    expect(remainingPageStep(50, 120)).toBe(50);
    expect(remainingPageStep(100, 120)).toBe(20);
    expect(remainingPageStep(120, 120)).toBe(0);
  });

  it("builds external list URLs for GitHub, GitLab, and Bitbucket", () => {
    expect(forgeExternalListUrl("https://github.com/acme/app/", "pulls", "git_hub")).toBe(
      "https://github.com/acme/app/pulls",
    );
    expect(forgeExternalListUrl("https://github.com/acme/app", "issues", "git_hub")).toBe(
      "https://github.com/acme/app/issues",
    );
    expect(forgeExternalListUrl("https://github.com/acme/app", "actions", "git_hub")).toBe(
      "https://github.com/acme/app/actions",
    );
    expect(forgeExternalListUrl("https://github.com/acme/app", "releases", "git_hub")).toBe(
      "https://github.com/acme/app/releases",
    );

    expect(forgeExternalListUrl("https://gitlab.com/acme/team/app", "pulls", "git_lab")).toBe(
      "https://gitlab.com/acme/team/app/-/merge_requests",
    );
    expect(forgeExternalListUrl("https://gitlab.com/acme/team/app", "issues", "git_lab")).toBe(
      "https://gitlab.com/acme/team/app/-/issues",
    );
    expect(forgeExternalListUrl("https://gitlab.com/acme/team/app", "actions", "git_lab")).toBe(
      "https://gitlab.com/acme/team/app/-/pipelines",
    );

    expect(forgeExternalListUrl("https://bitbucket.org/acme/app", "pulls", "bitbucket")).toBe(
      "https://bitbucket.org/acme/app/pull-requests",
    );
    expect(forgeExternalListUrl("https://bitbucket.org/acme/app", "actions", "bitbucket")).toBe(
      "https://bitbucket.org/acme/app/pipelines",
    );

    expect(forgeExternalListUrl("", "pulls", "git_hub")).toBe("");
  });

  it("produces footer copy with Open all {total} link when total exceeds loaded", () => {
    expect(truncationFooterCopy(200, 640, "open issues", "GitHub")).toEqual({
      summary: "Showing 200 of 640 open issues",
      linkLabel: "Open all 640 on GitHub",
    });
    expect(truncationFooterCopy(200, undefined, "open issues", "GitHub")).toEqual({
      summary: "Showing 200 open issues; more exist",
      linkLabel: "Open all on GitHub",
    });
  });
});
