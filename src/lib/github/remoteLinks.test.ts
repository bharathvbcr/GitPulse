import { describe, expect, it } from "vitest";
import { forgeListingUrl, formatRemoteCount, resolveForgeKind } from "./remoteLinks";

describe("formatRemoteCount", () => {
  it("renders exact total_count when known and >= loaded", () => {
    expect(formatRemoteCount(30, true, 87)).toBe("87");
    expect(formatRemoteCount(50, true, 1250)).toBe("1,250");
    expect(formatRemoteCount(12, false, 12)).toBe("12");
  });

  it("renders N+ when truncated without an exact total_count", () => {
    expect(formatRemoteCount(50, true, null)).toBe("50+");
    expect(formatRemoteCount(30, true, undefined)).toBe("30+");
    expect(formatRemoteCount(20, true)).toBe("20+");
  });

  it("falls back to N+ if a stale total_count is smaller than loaded while truncated", () => {
    expect(formatRemoteCount(50, true, 10)).toBe("50+");
  });

  it("renders the bare count when not truncated", () => {
    expect(formatRemoteCount(14, false, null)).toBe("14");
    expect(formatRemoteCount(0, false, undefined)).toBe("0");
  });
});

describe("resolveForgeKind", () => {
  it("prefers an explicit discovered kind and otherwise classifies hostnames", () => {
    expect(resolveForgeKind("git.corp.internal", null, "git_lab")).toBe("git_lab");
    expect(resolveForgeKind("gitlab.com")).toBe("git_lab");
    expect(resolveForgeKind("gitlab.acme.org")).toBe("git_lab");
    expect(resolveForgeKind("bitbucket.org")).toBe("bitbucket");
    expect(resolveForgeKind("github.com")).toBe("git_hub");
    expect(resolveForgeKind("github.corp.example")).toBe("git_hub");
  });
});

describe("forgeListingUrl", () => {
  it("builds GitHub section URLs from validated https repo URLs", () => {
    expect(forgeListingUrl("https://github.com/acme/app", "prs", "git_hub")).toBe(
      "https://github.com/acme/app/pulls",
    );
    expect(forgeListingUrl("https://github.com/acme/app/", "issues", "git_hub")).toBe(
      "https://github.com/acme/app/issues",
    );
    expect(forgeListingUrl("https://github.com/acme/app", "workflows", "git_hub")).toBe(
      "https://github.com/acme/app/actions",
    );
    expect(forgeListingUrl("https://github.com/acme/app", "runs", "git_hub")).toBe(
      "https://github.com/acme/app/actions",
    );
    expect(forgeListingUrl("https://github.com/acme/app", "releases", "git_hub")).toBe(
      "https://github.com/acme/app/releases",
    );
  });

  it("builds GitLab section URLs including nested subgroups", () => {
    expect(
      forgeListingUrl("https://gitlab.com/acme/platform/core", "prs", "git_lab"),
    ).toBe("https://gitlab.com/acme/platform/core/-/merge_requests");
    expect(
      forgeListingUrl("https://gitlab.com/acme/platform/core", "issues", "git_lab"),
    ).toBe("https://gitlab.com/acme/platform/core/-/issues");
    expect(
      forgeListingUrl("https://gitlab.com/acme/platform/core", "runs", "git_lab"),
    ).toBe("https://gitlab.com/acme/platform/core/-/pipelines");
    expect(
      forgeListingUrl("https://gitlab.com/acme/platform/core", "releases", "git_lab"),
    ).toBe("https://gitlab.com/acme/platform/core/-/releases");
  });

  it("builds Bitbucket section URLs", () => {
    expect(forgeListingUrl("https://bitbucket.org/acme/web", "prs", "bitbucket")).toBe(
      "https://bitbucket.org/acme/web/pull-requests",
    );
    expect(forgeListingUrl("https://bitbucket.org/acme/web", "issues", "bitbucket")).toBe(
      "https://bitbucket.org/acme/web/issues",
    );
    expect(forgeListingUrl("https://bitbucket.org/acme/web", "runs", "bitbucket")).toBe(
      "https://bitbucket.org/acme/web/pipelines",
    );
  });

  it("rejects non-HTTPS, credentialed, query/hash, or incomplete URLs", () => {
    expect(forgeListingUrl("", "prs")).toBeNull();
    expect(forgeListingUrl("http://github.com/acme/app", "prs")).toBeNull();
    expect(forgeListingUrl("javascript:alert(1)", "prs")).toBeNull();
    expect(forgeListingUrl("https://user:pass@github.com/acme/app", "prs")).toBeNull();
    expect(forgeListingUrl("https://github.com/acme/app?foo=bar", "prs")).toBeNull();
    expect(forgeListingUrl("https://github.com/acme/app#top", "prs")).toBeNull();
    expect(forgeListingUrl("https://github.com/acme", "prs")).toBeNull();
  });
});
