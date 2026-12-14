import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";

const source = readFileSync(new URL("./ForgeImportModal.svelte", import.meta.url), "utf8");

describe("ForgeImportModal", () => {
  it("renders nothing when closed", () => {
    const { body } = render(ForgeImportModal, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="forge-import-modal"');
  });

  it("renders GitLab/Bitbucket forge controls when open on forge tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge" },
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

  it("uses ResourcePane for MRs, pipelines, and releases and removes raw outbox_seed debug copy", () => {
    expect(source).toContain('testId="forge-prs-pane"');
    expect(source).toContain('testId="forge-pipelines-pane"');
    expect(source).toContain('testId="forge-releases-pane"');
    expect(source).toContain('testId="forge-issues-pane"');
    expect(source).not.toContain("outbox_seed.state");
    expect(source).not.toContain("confirmed={String(item.outbox_seed.confirmed)}");
  });
});
