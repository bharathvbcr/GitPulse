import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";
import { TRACKER_SETTINGS_STORAGE_KEY } from "../../forge/trackerSettings";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "ForgeImportModal.svelte"),
  "utf8",
);

describe("ForgeImportModal", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("renders nothing when closed", () => {
    const { body } = render(ForgeImportModal, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="forge-import-modal"');
  });

  it("renders Linear/Jira tracker controls and Keychain token save input when open and retires the legacy GitLab/Bitbucket tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="forge-import-modal"');
    const labelledBy = /aria-labelledby="([^"]+)"/.exec(body)?.[1];
    expect(labelledBy).toBeTruthy();
    expect(body).toContain(`id="${labelledBy}"`);
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain('data-testid="tracker-token-input"');
    expect(body).toContain('data-testid="tracker-save-token-btn"');
    expect(body).toContain("Save to Keychain");
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
    expect(body).not.toContain('data-testid="forge-discover-btn"');
    expect(body).not.toContain('data-testid="forge-load-btn"');
    expect(body).not.toContain("acme.atlassian.net");
    expect(body).not.toContain("outbox:");
  });

  it("removes internal outbox debug text from the modal template", () => {
    expect(source).not.toContain("outbox:");
  });

  it("restores persisted Jira settings when reopened without hardcoded placeholder URL", () => {
    const stored = new Map<string, string>([
      [
        TRACKER_SETTINGS_STORAGE_KEY,
        JSON.stringify({
          trackerKind: "jira",
          linearTeamKey: "ENG",
          jiraBaseUrl: "https://waylode.atlassian.net",
          jiraJql: "project = WAY ORDER BY updated DESC",
          jiraEmail: "ada@waylode.dev",
          fetchLimit: 30,
        }),
      ],
    ]);
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => stored.get(k) ?? null,
      setItem: (k: string, v: string) => {
        stored.set(k, v);
      },
    });

    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="jira-site-input"');
    expect(body).toContain("https://waylode.atlassian.net");
    expect(body).toContain("project = WAY ORDER BY updated DESC");
    expect(body).toContain("ada@waylode.dev");
    expect(body).not.toContain("acme.atlassian.net");
  });
});
