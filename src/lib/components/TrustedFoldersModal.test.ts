import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TrustedFoldersModal from "./TrustedFoldersModal.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const appSource = readFileSync(join(here, "..", "..", "App.svelte"), "utf8");
const settingsSource = readFileSync(join(here, "SettingsModal.svelte"), "utf8");
const importerSource = readFileSync(join(here, "settings", "WorkspaceImportModal.svelte"), "utf8");
const bannerSource = readFileSync(join(here, "TrustExtensionBanner.svelte"), "utf8");

describe("TrustedFoldersModal", () => {
  it("renders nothing when closed and mounts TrustedFoldersSetting when open", () => {
    expect(render(TrustedFoldersModal, { props: { isOpen: false } }).body).not.toContain(
      'data-testid="trusted-folders-modal"',
    );
    const { body } = render(TrustedFoldersModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="trusted-folders-modal"');
    expect(body).toContain('data-testid="trusted-folders-setting"');
    expect(body).toContain("Trusted folders");
  });
});

describe("welcome screen onboarding wiring", () => {
  it("exposes Open, Clone, Import from IDE, and Trusted folders on the welcome screen", () => {
    const welcomeStart = appSource.indexOf("<!-- Welcome & Open Repository Screen -->");
    const welcomeEnd = appSource.indexOf("{:else}", welcomeStart);
    const welcome = appSource.slice(welcomeStart, welcomeEnd);
    expect(welcome).toContain("Open repository");
    expect(welcome).toContain("Clone repository");
    expect(welcome).toContain('data-testid="welcome-import-ide-btn"');
    expect(welcome).toContain("Import from IDE");
    expect(welcome).toContain('data-testid="welcome-trusted-folders-btn"');
    expect(welcome).toContain("Trusted folders");
  });

  it("hosts WorkspaceImportModal and TrustedFoldersModal lazily from App.svelte and shares importer with SettingsModal", () => {
    expect(appSource).toContain("loadWorkspaceImportModal");
    expect(appSource).toContain("loadTrustedFoldersModal");
    expect(appSource).toContain("onOpenWorkspaceImporter: openWorkspaceImportDialog");
    expect(settingsSource).toContain("onOpenWorkspaceImporter?.()");
    expect(settingsSource).not.toContain("WorkspaceImportModal.svelte");
  });

  it("passes expectedIdentity when granting folder trust in WorkspaceImportModal and TrustExtensionBanner", () => {
    expect(importerSource).toContain('"cmd_inspect_trusted_folder"');
    expect(importerSource).toContain('"cmd_grant_trusted_folder"');
    expect(importerSource).toContain("expectedIdentity: folder.identity");
    expect(importerSource).toContain("isFolderTrustEligible");
    expect(bannerSource).toContain("folderOffer(preview, invoke)");
    expect(bannerSource).toContain('"cmd_grant_trusted_folder"');
    expect(bannerSource).toContain("expectedIdentity");
  });
});
