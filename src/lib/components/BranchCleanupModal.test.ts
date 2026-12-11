import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "BranchCleanupModal.svelte"),
  "utf8",
);

describe("BranchCleanupModal backups read failure", () => {
  const start = source.indexOf("async function loadBackups()");
  const load = source.slice(start, source.indexOf("\n  }", start));

  it("records why the list could not be read and clears it on a good read", () => {
    expect(source).toContain("let backupsError = $state<string | null>(null);");
    const [ok, failed] = load.split("} catch");
    expect(ok).toContain("backupsError = null;");
    expect(failed).toContain('backupsError = reportPanelError("branch-cleanup", err);');
  });

  it("records the failure in diagnostics, redacted, under its own name", () => {
    // formatError would show the text but leave no record and skip the
    // credential redaction the diagnostics seam applies. The modal opens from
    // several surfaces (the Ops pane that named it is retired), so it reports
    // as itself.
    expect(source).toContain('import { reportPanelError } from "../diagnostics/report";');
    expect(source).not.toContain("formatError");
  });

  it("says a retry is running, so a repeated identical failure is not mistaken for no reaction", () => {
    const [, failed] = load.split("} catch");
    expect(load).toContain("backupsLoading = true;");
    expect(failed).toContain("finally {");
    expect(failed).toContain("if (seq === backupsSeq) backupsLoading = false;");
    const view = source.slice(source.indexOf("{#if backupsError}"));
    const errorView = view.slice(0, view.indexOf("{:else if backups.length === 0}"));
    expect(errorView).toContain("disabled={backupsLoading}");
    expect(errorView).toContain('{backupsLoading ? "Trying again…" : "Try again"}');
  });

  it("never lets the empty-state sentence stand in for a failed read", () => {
    const view = source.slice(source.indexOf("<!-- Backups List View -->"));
    const errorBranch = view.indexOf("{#if backupsError}");
    const emptyBranch = view.indexOf("{:else if backups.length === 0}");
    expect(errorBranch).toBeGreaterThan(-1);
    // The error branch is the first one, so the empty state is its else.
    expect(emptyBranch).toBeGreaterThan(errorBranch);
    expect(view.indexOf("No branch backups found")).toBeGreaterThan(emptyBranch);
    const errorView = view.slice(errorBranch, emptyBranch);
    expect(errorView).toContain('role="alert"');
    expect(errorView).toContain("Couldn't read branch backups.");
    expect(errorView).toContain("{backupsError}");
    expect(errorView).toContain("onclick={() => void loadBackups()}");
    expect(errorView).toContain("Try again");
  });

  it("does not print a count for a list it could not read", () => {
    expect(source).toContain('Backups ({backupsError ? "?" : backups.length})');
  });
});

describe("BranchCleanupModal scan trigger", () => {
  it("rescans only when the modal opens or the repository changes", () => {
    // repoStore publishes a fresh object per keystroke and per status poll;
    // reading `$repoStore.currentPath` in the effect rescanned on each one
    // and reset the reader's selection to the defaults.
    expect(source).toContain("const scanRepoPath = $derived($currentRepoPath);");
    const call = source.indexOf("void loadBackups();");
    expect(call).toBeGreaterThan(-1);
    const effect = source.slice(source.lastIndexOf("$effect(() => {", call), call);
    expect(effect).toContain("if (isOpen && scanRepoPath)");
    expect(effect).not.toContain("$repoStore");
    // runScan reads the filters before its first await; untracked, so a
    // filter edit rescans through its own onchange and not a second time here.
    expect(effect).toContain("untrack(() => {");
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(effect.indexOf("void runScan();"));
  });
});

describe("BranchCleanupModal selection", () => {
  it("selects and sends branches by full ref, never by listed name", () => {
    // A local `feature` and `origin/feature` are two rows; the name alone
    // cannot tell the backend which one the person ticked.
    expect(source).toContain("let selectedRefs = $state<Set<string>>(new Set());");
    expect(source).toContain("selectedRefs.has(branch.full_ref)");
    expect(source).toContain("toggleBranch(branch.full_ref)");
    expect(source).toContain("next.add(b.full_ref);");
    expect(source).toContain("const branchesToClean = Array.from(selectedRefs);");
    expect(source).not.toContain("selectedNames");
    expect(source).not.toMatch(/selectedRefs\.(has|add)\((b|branch)\.name\)/);
  });

  it("reports the deleted count against the selection", () => {
    expect(source).toContain("cleanedToast(res.deleted.length, branchesToClean.length)");
  });

  it("scopes the header checkbox to the current page while preserving cross-page selections", () => {
    expect(source).toContain('ariaLabel="Select all on current page"');
    expect(source).toContain("indeterminate={somePageSelected}");
    expect(source).toContain("selected across all pages");
    // togglePageSelection mutates a copy of selectedRefs instead of wiping other pages.
    const start = source.indexOf("function togglePageSelection()");
    const fn = source.slice(start, source.indexOf("\n  }", start));
    expect(fn).toContain("const next = new Set(selectedRefs);");
    expect(fn).toContain("next.delete(b.full_ref);");
    expect(fn).toContain("next.add(b.full_ref);");
  });
});

describe("BranchCleanupModal pagination, warnings, and non-standard refs", () => {
  it("requests paginated scans and pages via deadbranchScanPage with debounced server-side search", () => {
    expect(source).toContain("DEADBRANCH_PAGE_SIZE");
    expect(source).toContain("deadbranchScanPage(");
    expect(source).toContain("oninput={onQueryInput}");
    expect(source).toContain("Showing {rangeStart.toLocaleString()}-{rangeEnd.toLocaleString()} of {totalMatching.toLocaleString()} matching");
    expect(source).toContain("Previous");
    expect(source).toContain("Next");
    expect(source).toContain("Page {currentPage} of {totalPages}");
  });

  it("renders scope-accurate scan counts, remote skipped context, and unchecked squash count", () => {
    expect(source).toContain("scanResult.total_scanned.toLocaleString()");
    expect(source).toContain("scanResult.remote_skipped_count");
    expect(source).toContain("scanResult.unchecked_squash_count");
  });

  it("renders all backend warnings in a gp-notice banner", () => {
    expect(source).toContain("scanResult && scanResult.warnings.length > 0");
    expect(source).toContain('class="gp-notice mx-0! mt-0! flex items-start gap-2" data-tone="warn" role="status"');
    expect(source).toContain("{#each scanResult.warnings as warning, idx (idx)}");
  });

  it("renders a collapsible read-only non_standard_refs disclosure bar excluded from selection", () => {
    expect(source).toContain("scanResult?.non_standard_refs && scanResult.non_standard_refs.total_refs > 0");
    expect(source).toContain("aria-expanded={nonStandardExpanded}");
    expect(source).toContain("Non-standard refs ({inv.total_refs} read-only)");
    expect(source).toContain("never deleted by branch cleanup");
  });

  it("handles scan_session_expired errors with an actionable one-click rescan notice", () => {
    expect(source).toContain('ipcErrorKind(err) === "scan_session_expired"');
    expect(source).toContain("sessionExpired = true;");
    expect(source).toContain("{#if sessionExpired}");
    expect(source).toContain("This scan session expired.");
  });

  it("invalidates active scan sessions on repo change, rescan, cleanup, and restore", () => {
    const matches = source.match(/invalidateScanSession\(\)/g) ?? [];
    // runScan, repo-change effect, executeClean, executeRestore (+ function definition = 5)
    expect(matches.length).toBeGreaterThanOrEqual(5);
  });
});
