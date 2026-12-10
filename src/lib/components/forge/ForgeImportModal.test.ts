import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";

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

  it("renders all four issue tracker providers without hardcoded acme.atlassian.net or outbox_seed text", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "trackers", repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain('data-testid="linear-token-input"');
    expect(body).toContain('data-testid="tracker-provider-github"');
    expect(body).toContain('data-testid="tracker-provider-jira"');
    expect(body).toContain('data-testid="tracker-provider-linear"');
    expect(body).toContain('data-testid="tracker-provider-trello"');
    expect(body).toContain("GitHub");
    expect(body).toContain("Jira");
    expect(body).toContain("Linear");
    expect(body).toContain("Trello");
    expect(body).not.toContain("acme.atlassian.net");
    expect(body).not.toContain("outbox:");
  });
});
