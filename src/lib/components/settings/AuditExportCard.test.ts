import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import AuditExportCard from "./AuditExportCard.svelte";

describe("AuditExportCard (Primary)", () => {
  it("renders two-tab audit export view with local JSON/CSV controls", () => {
    const { body } = render(AuditExportCard, { props: { repoPath: "/tmp/demo-repo" } });
    expect(body).toContain('data-testid="audit-export-card"');
    expect(body).toContain('data-testid="audit-tab-local"');
    expect(body).toContain('data-testid="audit-tab-siem"');
    expect(body).toContain('data-testid="audit-format-select"');
    expect(body).toContain('data-testid="audit-since-input"');
    expect(body).toContain('data-testid="audit-limit-input"');
    expect(body).toContain('data-testid="audit-export-btn"');
    expect(body).toContain("JSON (.json)");
    expect(body).toContain("CSV (.csv");
  });
});
