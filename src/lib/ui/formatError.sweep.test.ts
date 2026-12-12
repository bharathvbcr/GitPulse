import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));

/**
 * Files covered by the formatError sweep. Every error-stringification site
 * in these files must go through formatError so object-shaped IPC
 * rejections render as readable JSON instead of "[object Object]".
 */
const SWEPT_FILES = [
  "../stores/repoStore.ts",
  "../stores/graphStore.ts",
  "../stores/harnessStore.ts",
  "../../../packages/waylode-ui/src/components/WorktreesPanel.svelte",
  "../../../packages/waylode-ui/src/components/LocalModelServers.svelte",
  "../../../packages/waylode-ui/src/components/BranchNameSuggestion.svelte",
  "../../../packages/waylode-ui/src/components/PolicyActivity.svelte",
  "../../../packages/waylode-ui/src/components/BranchTagCleanup.svelte",
  "../../../packages/waylode-ui/src/components/OutgoingCommitReview.svelte",
  "../../../packages/waylode-ui/src/components/IssueTaskActions.svelte",
  "../../../packages/waylode-ui/src/components/ReleasePublish.svelte",
  "../../../packages/waylode-ui/src/components/ConflictEditor.svelte",
  "../../../packages/waylode-ui/src/components/CodeStackViewer.svelte",
  "../../../packages/waylode-ui/src/components/CoverageViewer.svelte",
  "../../../packages/waylode-ui/src/components/BlameViewer.svelte",
  "../../../packages/waylode-ui/src/components/FileViewer.svelte",
  "../../../packages/waylode-ui/src/components/files/FileTreePanel.svelte",
  "../../../packages/waylode-ui/src/components/files/CodeViewer.svelte",
  "../../../packages/waylode-ui/src/components/CommitDetails.svelte",
  "../../../packages/waylode-ui/src/components/CommitComposer.svelte",
  "../../../packages/waylode-ui/src/components/ReflogViewer.svelte",
  "../../../packages/waylode-ui/src/components/BranchList.svelte",
  "../desktop/nativeShell.ts",
];

// Matches String(err), String(reason), String(error), String(e) — the
// rejection-stringifying shapes. Legitimate uses like String(id) do not
// start with an error identifier.
const RAW_ERROR_STRINGIFY = /\bString\(\s*(err|reason|error|e)\b/;

// Panels migrated to the diagnostics seam report through `reportPanelError`,
// while stores that need the same redaction-safe text use
// `formatDiagnosticFailure` directly. Each path delegates to formatError;
// raw String(err) satisfies none of them.
const FORMATTER_SEAM = [
  { marker: "formatError(", importNeedle: "ui/formatError" },
  // The verbatim renderer, for text that goes to a log rather than a screen.
  { marker: "formatErrorRaw(", importNeedle: "ui/formatError" },
  { marker: "reportPanelError(", importNeedle: "diagnostics/report" },
  { marker: "formatDiagnosticFailure(", importNeedle: "diagnostics/diagnostics" },
  // The on-screen variant: `formatError` plain copy for a runtime fault,
  // `formatDiagnosticFailure` for what the backend said (diagnostics/report.ts).
  { marker: "formatDisplayFailure(", importNeedle: "diagnostics/report" },
  // User-facing failure copy: the reason is `formatError(err)`, flattened
  // and capped (ui/copy/describeFailure.ts), so it is the same seam.
  { marker: "describeFailure(", importNeedle: "ui/copy/describeFailure" },
  // The same file's `describeError(err)`: `formatError` for what the backend
  // said, plain copy plus a Diagnostics entry for a runtime fault.
  { marker: "describeError(", importNeedle: "ui/copy/describeFailure" },
] as const;

function routesThroughFormatter(source: string): boolean {
  return FORMATTER_SEAM.some(
    ({ marker, importNeedle }) => source.includes(marker) && source.includes(importNeedle),
  );
}

describe("formatError sweep", () => {
  it("leaves no raw rejection stringification behind", () => {
    const offenders: string[] = [];
    for (const rel of SWEPT_FILES) {
      const source = readFileSync(join(here, rel), "utf8");
      if (RAW_ERROR_STRINGIFY.test(source)) offenders.push(rel);
    }
    expect(offenders).toEqual([]);
  });

  it("routes every swept file's rejections through formatError or the diagnostics seam", () => {
    const offenders: string[] = [];
    for (const rel of SWEPT_FILES) {
      const source = readFileSync(join(here, rel), "utf8");
      if (!routesThroughFormatter(source)) offenders.push(rel);
    }
    expect(offenders).toEqual([]);
  });
});
