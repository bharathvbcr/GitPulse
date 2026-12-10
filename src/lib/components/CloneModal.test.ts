import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CloneModal from "./CloneModal.svelte";

const source = readFileSync(new URL("./CloneModal.svelte", import.meta.url), "utf8");

describe("CloneModal", () => {
  it("renders nothing when closed", () => {
    const { body } = render(CloneModal, { props: { isOpen: false } });
    expect(body).not.toContain('role="dialog"');
  });

  it("renders on the shared Dialog shell with an accessible directory picker button", () => {
    const { body } = render(CloneModal, { props: { isOpen: true } });
    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-modal="true"');
    expect(body).toContain('aria-labelledby="clone-modal-title"');
    expect(body).toContain('id="clone-modal-title"');
    expect(body).toContain('aria-label="Choose directory"');
    expect(body).toContain("Browse");
    expect(body).toContain("Esc to close");
  });

  it("blocks dismissal while a clone is in flight", () => {
    expect(source).toContain("<Dialog");
    expect(source).toContain("dismissable={!isCloning}");
  });
});
