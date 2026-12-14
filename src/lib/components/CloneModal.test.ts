import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CloneModal from "./CloneModal.svelte";

const modalSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "CloneModal.svelte"),
  "utf8",
);

describe("CloneModal", () => {
  it("renders destination input when open", () => {
    const { body } = render(CloneModal, { props: { isOpen: true } });
    expect(body).toContain("Clone Git repository");
    expect(body).toContain('id="clone-dest"');
  });

  it("queries cmd_list_trusted_folders to default targetDir and defers duplicate open prompt", () => {
    expect(modalSource).toContain('invoke<FolderList>("cmd_list_trusted_folders")');
    expect(modalSource).toContain("firstLiveTrustedFolder(list)");
    expect(modalSource).toContain("repoStore.openRepo(clonedPath, { deferTrust: true })");
  });
});
