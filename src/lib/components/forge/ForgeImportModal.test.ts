import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import ForgeImportModal from "./ForgeImportModal.svelte";
import { isMissingCredentialError } from "../../forge/client";

const modalSource = readFileSync(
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

  it("detects missing credential errors and wires the Open Integrations shortcut", () => {
    expect(
      isMissingCredentialError(
        "Linear import requires a token in Settings → Integrations or LINEAR_API_KEY environment variable",
      ),
    ).toBe(true);
    expect(
      isMissingCredentialError(
        "GitLab authentication required for gitlab.com (HTTP 401). Save a token in Settings → Integrations or set GITLAB_TOKEN.",
      ),
    ).toBe(true);
    expect(isMissingCredentialError("Network timeout")).toBe(false);
    expect(isMissingCredentialError(null)).toBe(false);

    expect(modalSource).toContain('data-testid="forge-open-integrations-btn"');
    expect(modalSource).toContain("Open Integrations");
    expect(modalSource).toContain('section: "integrations"');
  });
});
