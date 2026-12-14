import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorkspaceImportModal from "./WorkspaceImportModal.svelte";
import CustomLaunchersEditor from "./CustomLaunchersEditor.svelte";
import DiagnosticsBundleCard from "./DiagnosticsBundleCard.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const bundleCardSource = readFileSync(join(here, "DiagnosticsBundleCard.svelte"), "utf8");

describe("Settings Wave-3 Platform Ops & Custom Launchers UI", () => {
  it("renders WorkspaceImportModal when open", () => {
    expect(render(WorkspaceImportModal, { props: { isOpen: false } }).body).not.toContain(
      'data-testid="workspace-import-modal"',
    );
    const { body } = render(WorkspaceImportModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="workspace-import-modal"');
    expect(body).toContain("Import from Cursor / VS Code / GitKraken");
    expect(body).toContain('data-testid="workspace-import-scan-btn"');
  });

  it("renders CustomLaunchersEditor for tools.json profiles", () => {
    const { body } = render(CustomLaunchersEditor, { props: { active: false } });
    expect(body).toContain('data-testid="custom-launchers-editor"');
    expect(body).toContain('data-testid="launcher-id-input"');
    expect(body).toContain('data-testid="launcher-binary-input"');
    expect(body).toContain('data-testid="custom-launchers-save-btn"');
  });

  it("renders 1-click Redacted Diagnostics Bundle exporter with private repo and branch warning", () => {
    const { body } = render(DiagnosticsBundleCard, { props: { compact: false } });
    expect(body).toContain('data-testid="diagnostics-bundle-card"');
    expect(body).toContain('data-testid="export-diagnostics-bundle-btn"');
    expect(body).toContain("dc-redact");
    expect(body).toMatch(/private repository and branch names/i);
    // Compact mode (used inside DiagnosticsModal) hides the header paragraph, so
    // the receipt block must also remind users before copying or downloading.
    const receiptBlock = bundleCardSource.slice(bundleCardSource.indexOf("{#if receipt}"));
    expect(receiptBlock).toContain('data-testid="diagnostics-bundle-privacy-note"');
    expect(receiptBlock).toMatch(/private repository and branch names/i);
  });
});
