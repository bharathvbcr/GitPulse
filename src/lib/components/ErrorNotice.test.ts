import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import ErrorNotice from "./ErrorNotice.svelte";
import {
  INTERNAL_ERROR_COPY,
  formatError,
  setProgrammingErrorSink,
} from "../ui/formatError";

const here = dirname(fileURLToPath(import.meta.url));
const read = (rel: string) => readFileSync(join(here, rel), "utf8");

afterEach(() => {
  setProgrammingErrorSink(null);
});

describe("ErrorNotice", () => {
  it("renders a danger gp-notice with role=alert and the message", () => {
    const { body } = render(ErrorNotice, {
      props: {
        message: "Mavi couldn't reach its host.",
        testId: "mavi-init-error",
      },
    });
    expect(body).toContain('class="gp-notice');
    expect(body).toContain('data-tone="danger"');
    expect(body).toContain('role="alert"');
    expect(body).toContain('data-testid="mavi-init-error"');
    expect(body).toContain("Mavi couldn't reach its host.");
    expect(body).not.toContain("<button");
  });

  it("renders Retry and Dismiss controls using gp-btn and gp-icon-btn", () => {
    const { body } = render(ErrorNotice, {
      props: {
        message: "Failed to load worktrees.",
        onRetry: () => {},
        onDismiss: () => {},
      },
    });
    expect(body).toContain('class="gp-btn shrink-0"');
    expect(body).toContain('data-size="sm"');
    expect(body).toContain(">Retry<");
    expect(body).toContain('class="gp-icon-btn shrink-0"');
    expect(body).toContain('aria-label="Dismiss"');
    expect(body).not.toMatch(/<button[^>]*\bdisabled\b/);
    expect(body).not.toContain("aria-busy");
  });

  it("disables Retry and marks aria-busy while retrying is true", () => {
    const { body } = render(ErrorNotice, {
      props: {
        message: "Host unavailable.",
        onRetry: () => {},
        retrying: true,
        retryLabel: "Retrying…",
      },
    });
    expect(body).toContain('aria-busy="true"');
    expect(body).toMatch(/<button[^>]*\bdisabled\b/);
    expect(body).toContain("animate-spin");
    expect(body).toContain("Retrying…");
  });

  it("omits the leading alert triangle in compact mode", () => {
    const normal = render(ErrorNotice, {
      props: { message: "Diff failed." },
    }).body;
    const compact = render(ErrorNotice, {
      props: { message: "Diff failed.", compact: true },
    }).body;
    expect(normal).toContain("<svg");
    expect(compact).not.toContain("<svg");
  });

  it("wires Retry and Dismiss button onclick handlers to onRetry and onDismiss", () => {
    const src = read("ErrorNotice.svelte");
    expect(src).toMatch(/onclick=\{onRetry\}/);
    expect(src).toMatch(/onclick=\{onDismiss\}/);
  });
});

describe("ErrorNotice and formatError wiring across Mavi, Settings, and Worktrees", () => {
  it("wires MaviView init error to ErrorNotice with retryInit and keeps retry available", () => {
    const src = read("mavi/MaviView.svelte");
    expect(src).toContain("async function retryInit()");
    expect(src).toContain("await maviStore.init();");
    expect(src).toContain("initError = null;");
    expect(src).toContain('formatError(e, "mavi")');
    expect(src).toContain("<ErrorNotice");
    expect(src).toContain("onRetry={() => void retryInit()}");
    expect(src).not.toContain("onDismiss={() => (initError = null)}");
    expect(src).toContain("retrying={retryingInit}");
  });

  it("wires MaviChanges loadPatch(change, force) and the Mavi error notice with Retry", () => {
    // The diff error is a structured MaviError (formatMaviError, backed by
    // formatError) rendered by MaviErrorNotice, which wraps the same notice.
    const src = read("mavi/MaviChanges.svelte");
    expect(src).toContain("async function loadPatch(change: FileChange, force = false)");
    expect(src).toContain('if (current === "loading") return;');
    expect(src).toContain("if (!force && current !== undefined) return;");
    expect(src).toContain('formatMaviError("diff"');
    expect(src).toContain("<MaviErrorNotice");
    expect(src).toContain("onRetry={() => void loadPatch(change, true)}");
  });

  it("wires WorktreesPanel hooksError and panel error to ErrorNotice with retry and dismiss", () => {
    // The hooks consent moved into the create-worktree modal with the form.
    const modal = read("CreateWorktreeModal.svelte");
    expect(modal).toContain('testId="worktrees-hooks-error"');
    // Retry repeats what failed: the save while editing, the read otherwise.
    expect(modal).toContain("onRetry={() => void (hooksEditing ? saveEditedHooks() : readHooksPreview())}");
    expect(modal).toContain("onDismiss={() => (hooksError = null)}");
    const src = read("WorktreesPanel.svelte");
    expect(src).toContain('testId="worktrees-panel-error"');
    expect(src).toContain("onRetry={() => void load()}");
    // Dismissing also withdraws the force-remove offer that hangs off the error.
    expect(src).toMatch(/onDismiss=\{\(\) => \{\s*error = null;\s*forceRemoveFallback = null;\s*\}\}/);
  });

  it("catches modStore.uninstall and renders settings errors via ErrorNotice with role=alert", () => {
    const mods = read("settings/ModsSettingsSection.svelte");
    expect(mods).toContain("async function uninstallMod(mod: InstalledModView)");
    expect(mods).toContain("await modStore.uninstall(mod.manifest.id);");
    expect(mods).toContain('errorMsg = formatError(e, "settings:mods");');
    expect(mods).toContain('testId="mods-settings-error"');
    expect(mods).toContain('role="alert">{mod.error}</div>');

    const profiles = read("settings/ProfilesSettingsSection.svelte");
    expect(profiles).toContain('errorMsg = formatError(e, "settings:profiles");');
    expect(profiles).toContain('testId="profiles-settings-error"');
  });

  it("formats TypeError into INTERNAL_ERROR_COPY and records it to Diagnostics sink", () => {
    const sink = vi.fn();
    setProgrammingErrorSink(sink);
    const fault = new TypeError("Cannot read properties of undefined (reading 'uninstall')");
    const formatted = formatError(fault, "settings:mods");
    expect(formatted).toBe(INTERNAL_ERROR_COPY);
    expect(sink).toHaveBeenCalledTimes(1);
    expect(sink).toHaveBeenCalledWith("settings:mods", fault);

    const { body } = render(ErrorNotice, {
      props: { message: formatted, compact: true },
    });
    expect(body).toContain('role="alert"');
    expect(body).toContain(INTERNAL_ERROR_COPY);
  });
});
