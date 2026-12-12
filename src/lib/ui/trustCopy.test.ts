import { describe, expect, it } from "vitest";
import { privacyLayers } from "../tools/productTourContent";
import { repoTrustBoundaryCopy } from "./platformCopy";

// A repository whose own Git files name no program to run opens for reading
// with nothing asked, and a repository inside a trusted folder is trusted with
// no record of its own. Copy that promised a prompt for every repository, or a
// check "per folder" before anything runs, described a product that no longer
// exists.
describe("what the trust copy promises", () => {
  it.each(["macos", "linux", "unknown"] as const)("says trust is about running the repository's own code, on %s", (os) => {
    const copy = repoTrustBoundaryCopy(os);
    expect(copy).toMatch(/runs a repository's own code/);
    expect(copy).toMatch(/hooks, scripts, installs, agents and terminals/);
    expect(copy).toMatch(/runs nothing opens for Git and read-only tools without asking/);
    expect(copy).not.toMatch(/Git hooks, tools, or local commands inside a repository/);
  });

  it("explains explicit repository trust approval on Windows without promising inert admission", () => {
    const copy = repoTrustBoundaryCopy("windows");
    expect(copy).toMatch(/runs a repository's own code/);
    expect(copy).toMatch(/hooks, scripts, installs, agents and terminals/);
    expect(copy).toMatch(/explicit repository trust approval/);
    expect(copy).not.toMatch(/without asking/);

    const layer = privacyLayers("windows").find((candidate) => candidate.id === "repo-trust");
    expect(layer?.summary).toMatch(/explicit approval/);
    expect(layer?.summary).not.toMatch(/without a prompt/);
  });

  it("does not promise the tour reader a per-folder check before scans, or a prompt for every repository", () => {
    const layer = privacyLayers("macos").find((candidate) => candidate.id === "repo-trust");
    expect(layer?.summary).toMatch(/before anything in a repository can run its own code/);
    expect(layer?.summary).toMatch(/opens for reading without a prompt/);
    expect(layer?.summary).not.toMatch(/Per-folder/);
  });
});
