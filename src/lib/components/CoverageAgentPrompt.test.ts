import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const source = readFileSync(new URL("./CoverageAgentPrompt.svelte", import.meta.url), "utf8");

describe("CoverageAgentPrompt", () => {
  it("finds the repository's agent session under the shared path identity, not an exact string", () => {
    // A session launched from a tab spelled /Code/App was invisible to the
    // prompt on /code/app: "View agent session" never appeared.
    expect(source).toContain("sameRepo(session.repoPath, repoPath, pathOptions)");
    expect(source).not.toMatch(/session\.repoPath === repoPath/);
  });

  it("auto-rescans once when the current repository session enters exited using module-level deduplication", () => {
    expect(source).toContain('session.status !== "exited"');
    expect(source).toContain("coverageSessionVerification.markHandled(session.id)");
    expect(source).toContain("untrack(() => onRescan())");
  });

  it("renders live verification copy instead of static manual rescan instructions", () => {
    expect(source).toContain("describeAgentVerification(recentSession.status, scanning, delta)");
    expect(source).not.toContain("Session status does not verify coverage. Rescan after the report is written.");
  });

  it("forwards unsuccessfulScripts and scanError into formatCoverageAgentPrompt", () => {
    expect(source).toContain("{ unsuccessfulScripts, scanError }");
  });
});
