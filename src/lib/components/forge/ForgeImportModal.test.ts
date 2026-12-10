import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";

const modalSource = readFileSync(new URL("./ForgeImportModal.svelte", import.meta.url), "utf8");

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

  it("offers opt-in outbox confirmation and Sync Hub navigation instead of a static read-only outbox_seed label", () => {
    expect(modalSource).not.toContain("outbox: {item.outbox_seed.state}");
    expect(modalSource).toContain("previewOutboxWrite");
    expect(modalSource).toContain("enqueueOutboxWrite");
    expect(modalSource).toContain("outbound_opt_in: true");
    expect(modalSource).toContain("confirm_payload_digest: item.preview.payload_digest");
    expect(modalSource).toContain('data-testid="tracker-open-sync-hub-btn"');
  });
});
