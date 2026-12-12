import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const source = readFileSync(new URL("./CloneModal.svelte", import.meta.url), "utf8");

describe("CloneModal trusted workspace onboarding contract", () => {
  it("loads trusted folders and inspects the selected destination directory", () => {
    expect(source).toContain('invoke<FolderList>("cmd_list_trusted_folders")');
    expect(source).toContain('invoke<FolderPreview>("cmd_inspect_trusted_folder"');
  });

  it("routes all folder trust grants through cmd_grant_trusted_folder with expectedIdentity", () => {
    expect(source).toContain('invoke<boolean>("cmd_grant_trusted_folder"');
    expect(source).toContain("expectedIdentity:");
  });

  it("never offers to trust a refused folder", () => {
    expect(source).toContain("!inspectedDest.refused");
    expect(source).toContain("if (preview.refused)");
    expect(source).toContain("refusedFolderMessage(");
  });

  it("previews the resolved checkout destination and shows trusted status", () => {
    expect(source).toContain("previewCloneDestination(targetDir, url)");
    expect(source).toContain('data-testid="clone-resolved-path"');
    expect(source).toContain("Trusted automatically");
  });

  it("keeps Clone repository copy in sentence case and allows cloning into untrusted folders", () => {
    expect(source).toContain('"Clone repository"');
    expect(source).not.toContain("Clone Repository");
    // Clone button disabled guard must NOT depend on isDestinationTrusted.
    expect(source).toContain(
      'disabled={!url.trim() || !targetDir.trim() || isCloning || depth === "invalid"}',
    );
  });
});
