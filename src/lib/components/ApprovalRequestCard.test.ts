import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ApprovalRequestCard from "./ApprovalRequestCard.svelte";
import { fallbackHostPlatform } from "../platform";
import { resetHostPlatformForTests } from "../stores/platformStore";

const source = readFileSync(new URL("./ApprovalRequestCard.svelte", import.meta.url), "utf8");

describe("ApprovalRequestCard", () => {
  afterEach(() => resetHostPlatformForTests());

  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "ApprovalRequestCard.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("renders primary Allow and danger Deny buttons with semantic gp-* classes, status chip, copy action, and modifier keycaps", () => {
    resetHostPlatformForTests({ ...fallbackHostPlatform(), os: "macos" });
    const { body } = render(ApprovalRequestCard, {
      props: {
        title: "Run a command?",
        statusLabel: "Needs review",
        copyText: "cargo test",
        allowLabel: "Allow once",
        denyLabel: "Deny",
        onAllow: () => {},
        onDeny: () => {},
      },
    });

    expect(body).toContain("gp-card");
    expect(body).toContain("gp-chip");
    expect(body).toContain("Needs review");
    expect(body).toContain('aria-label="Copy command"');
    expect(body).toContain('data-variant="primary"');
    expect(body).toContain('data-variant="danger"');
    expect(body).toContain("Allow once");
    expect(body).toContain("Deny");
    expect(body).toContain("⌘↵");
    expect(body).toContain("⌘⌫");
  });

  it("renders inline error alert and omits action footer when non-actionable", () => {
    const { body } = render(ApprovalRequestCard, {
      props: {
        title: "Permission request",
        statusLabel: "Confirmed",
        statusTone: "ok",
        actionable: false,
        error: "Grant creation failed",
      },
    });

    expect(body).toContain("Confirmed");
    expect(body).toContain('role="alert"');
    expect(body).toContain("Grant creation failed");
    expect(body).not.toContain('data-variant="primary"');
  });

  it("never binds single-key approval shortcuts and requires Cmd/Ctrl modifier chords", () => {
    expect(source).toContain("const mod = event.metaKey || event.ctrlKey;");
    expect(source).toContain("if (!mod || event.altKey || event.shiftKey) return;");
    expect(source).toContain('event.key === "Enter"');
    expect(source).toContain('event.key === "Backspace" || event.key === "Delete"');
  });
});
