import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import StackSyncInspector from "./StackSyncInspector.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "StackSyncInspector.svelte"),
  "utf8",
);

describe("StackSyncInspector", () => {
  it("renders the slide-over dialog when open", () => {
    const { body } = render(StackSyncInspector, {
      props: {
        open: true,
        repoPath: "/tmp/repo",
        onClose: () => {},
      },
    });
    expect(body).toContain('role="dialog"');
    expect(body).toContain('data-testid="stack-submit-preview"');
    expect(body).toContain("Stack Sync Inspector");
    expect(body).toContain('data-testid="stack-sync-mode-submit"');
    expect(body).toContain('data-testid="stack-sync-mode-post-merge"');
    expect(body).toContain('data-testid="stack-submit-execute-btn"');
  });

  it("renders nothing when closed", () => {
    const { body } = render(StackSyncInspector, {
      props: {
        open: false,
        repoPath: "/tmp/repo",
        onClose: () => {},
      },
    });
    expect(body).not.toContain('data-testid="stack-submit-preview"');
  });

  it("wires all three backend stack sync commands and live progress streaming", () => {
    expect(source).toContain('"cmd_stack_plan_sync"');
    expect(source).toContain('"cmd_stack_execute_sync"');
    expect(source).toContain('"cmd_stack_resume_sync"');
    expect(source).toContain('listen<StackSyncProgressEvent>("stack-sync-progress"');
    expect(source).toContain('data-testid="stack-sync-resume-banner"');
    expect(source).toContain('data-testid="stack-sync-resume-btn"');
    expect(source).toContain('data-testid="stack-sync-logs"');
  });
});
