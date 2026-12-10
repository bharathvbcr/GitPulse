import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";

const source = readFileSync(new URL("./ForgeImportModal.svelte", import.meta.url), "utf8");

describe("ForgeImportModal", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "ForgeImportModal.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders nothing when closed", () => {
    const { body } = render(ForgeImportModal, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="forge-import-modal"');
  });

  it("renders GitLab/Bitbucket forge controls when open on forge tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge" },
    });
    expect(body).toContain('data-testid="forge-import-modal"');
    expect(body).toContain('aria-modal="true"');
    expect(body).toContain('tabindex="-1"');
    expect(body).toContain("bg-black/50");
    expect(body).toContain('aria-labelledby="forge-import-modal-title"');
    expect(body).toContain('data-testid="forge-discover-btn"');
    expect(body).toContain('data-testid="forge-load-btn"');
    expect(body).toContain("GitLab");
    expect(body).toContain("Bitbucket");
  });

  it("renders Linear/Jira tracker controls when open on trackers tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "trackers", repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
  });

  it("uses isDialogEscape, focus trapping, busy guard, and pressedOnScrim drag protection", () => {
    expect(source).toContain('import { isDialogEscape } from "../../keyboard/dialogEscape";');
    expect(source).toContain("use:trapFocus");
    expect(source).toContain("if (busy || !isDialogEscape(event)) return;");
    expect(source).toContain("pressedOnScrim = event.target === event.currentTarget;");
    expect(source).toContain("const hit = pressedOnScrim && event.target === event.currentTarget;");
  });
});
