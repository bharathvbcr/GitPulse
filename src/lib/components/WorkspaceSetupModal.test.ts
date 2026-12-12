import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const modalSource = readFileSync(join(here, "WorkspaceSetupModal.svelte"), "utf8");

describe("WorkspaceSetupModal contract", () => {
  it("exposes all three setup modes in a tablist", () => {
    expect(modalSource).toContain('role="tablist"');
    expect(modalSource).toContain("Open local");
    expect(modalSource).toContain("Initialize new");
    expect(modalSource).toContain("Clone remote");
  });

  it("keeps advanced options collapsed by default for progressive disclosure", () => {
    expect(modalSource).toContain("let showAdvanced = $state(false);");
    expect(modalSource).toContain("aria-expanded={showAdvanced}");
  });

  it("invokes preflight inspection, init, and clone backend commands", () => {
    expect(modalSource).toContain('"cmd_inspect_workspace_target"');
    expect(modalSource).toContain('"cmd_init_repo"');
    expect(modalSource).toContain('"cmd_clone_repo"');
  });

  it("preserves clone progress listening and all clone options", () => {
    expect(modalSource).toContain('"clone-progress"');
    expect(modalSource).toContain("recurse_submodules: recurseSubmodules");
    expect(modalSource).toContain("Shallow clone depth");
    expect(modalSource).toContain("Checkout branch");
  });

  it("coordinates native trust admission after init and clone", () => {
    expect(modalSource).toContain("completeWorkspaceTrustAdmission");
    expect(modalSource).toContain('role="switch"');
    expect(modalSource).toContain("Will prompt once for native trust confirmation");
  });
});
