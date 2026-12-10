import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorkspaceImportModal from "./WorkspaceImportModal.svelte";
import CustomLaunchersEditor from "./CustomLaunchersEditor.svelte";
import DiagnosticsBundleCard from "./DiagnosticsBundleCard.svelte";
import ImportedMcpServersCard from "./ImportedMcpServersCard.svelte";

describe("Settings Wave-3 Platform Ops & Custom Launchers UI", () => {
  it("renders WorkspaceImportModal when open", () => {
    expect(render(WorkspaceImportModal, { props: { isOpen: false } }).body).not.toContain(
      'data-testid="workspace-import-modal"',
    );
    const { body } = render(WorkspaceImportModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="workspace-import-modal"');
    expect(body).toContain("Import from Cursor / VS Code / GitKraken");
    expect(body).toContain('<option value="conductor">Conductor</option>');
    expect(body).toContain('data-testid="workspace-import-scan-btn"');
    expect(body).toContain('data-testid="workspace-import-apply-btn"');
    expect(body).toContain("Import selected");
  });

  it("renders ImportedMcpServersCard for Waylode-managed MCP registry", () => {
    const { body } = render(ImportedMcpServersCard, { props: { active: false } });
    expect(body).toContain('data-testid="imported-mcp-servers-card"');
    expect(body).toContain("Waylode-managed MCP Registry");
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
});
