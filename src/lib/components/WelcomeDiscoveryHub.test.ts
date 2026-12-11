import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WelcomeDiscoveryHub from "./WelcomeDiscoveryHub.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WelcomeDiscoveryHub.svelte"),
  "utf8",
);

describe("WelcomeDiscoveryHub", () => {
  it("renders Scan a folder, Import from IDE, and Trusted folders controls without auto-scanning", () => {
    const { body } = render(WelcomeDiscoveryHub, {
      props: { onOpenImport: () => {} },
    });
    expect(body).toContain('data-testid="welcome-discovery-hub"');
    expect(body).toContain('data-testid="welcome-scan-folder-btn"');
    expect(body).toContain("Scan a folder");
    expect(body).toContain('data-testid="welcome-import-ide-btn"');
    expect(body).toContain("Import from IDE");
    expect(body).toContain('data-testid="welcome-trusted-folders-btn"');
    expect(body).toContain("Trusted folders");
    // No results panel is rendered before the user initiates a scan.
    expect(body).not.toContain('data-testid="welcome-discovery-results"');
  });

  it("gates folder trust actions on canTrustFolder and routes through cmd_grant_trusted_folder", () => {
    expect(source).toContain("canTrustFolder(preview)");
    expect(source).toContain('invoke<boolean>("cmd_grant_trusted_folder"');
    expect(source).toContain("expectedIdentity: preview.identity");
    expect(source).toContain("refusedFolderMessage(preview.path, preview.refused)");
  });

  it("does not invoke discovery automatically inside an effect or onMount", () => {
    expect(source).not.toContain("onMount");
    const effectBlocks = source.match(/\$effect\([\s\S]*?\n  \}\);/g) ?? [];
    for (const block of effectBlocks) {
      expect(block).not.toContain("discoverLocalRepos");
    }
  });
});
