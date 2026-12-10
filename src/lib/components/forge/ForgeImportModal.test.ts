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

  it("renders Linear/Jira tracker controls when open and retires the legacy GitLab/Bitbucket tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="forge-import-modal"');
    expect(body).toContain('aria-labelledby="forge-import-modal-title"');
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
    expect(body).not.toContain('data-testid="forge-discover-btn"');
    expect(body).not.toContain('data-testid="forge-load-btn"');
  });

  it("removes internal outbox debug text from the modal template", () => {
    expect(source).not.toContain("outbox:");
  });
});
