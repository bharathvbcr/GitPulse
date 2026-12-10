import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "ForgeImportModal.svelte"),
  "utf8",
);

describe("ForgeImportModal", () => {
  it("renders nothing when closed", () => {
    const { body } = render(ForgeImportModal, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="forge-import-modal"');
  });

  it("renders GitLab/Bitbucket forge controls when open on forge tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge", initialForgeTab: "issues" },
    });
    expect(body).toContain('data-testid="forge-import-modal"');
    expect(body).toContain('aria-labelledby="forge-import-modal-title"');
    expect(body).toContain('data-testid="forge-discover-btn"');
    expect(body).toContain('data-testid="forge-load-btn"');
    expect(body).toContain("GitLab");
    expect(body).toContain("Bitbucket");
  });

  it("renders Linear/Jira tracker controls when open on trackers tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "trackers", repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
  });

  it("formats request identifiers with native forge prefixes instead of hardcoding !", () => {
    expect(source).toContain("formatForgePrNumber(");
    expect(source).not.toContain("!{pr.number}");
    expect(source).not.toContain("`!${selectedPrNumber}`");
  });

  it("exposes Requests, Issues, and Pipelines inner tabs and routes links via openExternal", () => {
    expect(source).toContain('data-testid="forge-tab-requests"');
    expect(source).toContain('data-testid="forge-tab-issues"');
    expect(source).toContain('data-testid="forge-tab-pipelines"');
    expect(source).toContain('data-testid="forge-pipelines-refresh-btn"');
    expect(source).toContain("openExternal(pr.url)");
    expect(source).toContain("openExternal(issue.url)");
    expect(source).toContain("openExternal(run.url)");
    expect(source).not.toContain("window.open");
  });
});
