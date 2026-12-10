import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorkspaceImportModal from "./WorkspaceImportModal.svelte";
import CustomLaunchersEditor from "./CustomLaunchersEditor.svelte";
import DiagnosticsBundleCard from "./DiagnosticsBundleCard.svelte";
import AuditExportCard from "./AuditExportCard.svelte";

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

  it("renders 1-click Redacted Diagnostics Bundle exporter", () => {
    const { body } = render(DiagnosticsBundleCard, { props: { compact: false } });
    expect(body).toContain('data-testid="diagnostics-bundle-card"');
    expect(body).toContain('data-testid="export-diagnostics-bundle-btn"');
    expect(body).toContain("dc-redact");
  });

  it("renders Local Audit Log Export card with JSON/CSV format, since_ts, and limit controls", () => {
    const { body } = render(AuditExportCard);
    expect(body).toContain('data-testid="primary-audit-export-card"');
    expect(body).toContain('data-testid="primary-audit-export-format"');
    expect(body).toContain('data-testid="primary-audit-export-since"');
    expect(body).toContain('data-testid="primary-audit-export-limit"');
    expect(body).toContain('data-testid="primary-audit-export-btn"');
    expect(body).toContain("CSV (.csv)");
    expect(body).toContain("JSON (.json)");
  });
});
