import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { ComponentProps } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TextField from "./TextField.svelte";

const source = readFileSync(new URL("./TextField.svelte", import.meta.url), "utf8");

function inputTag(html: string): string {
  const tag = /<input\b[^>]*>/.exec(html)?.[0];
  if (!tag) throw new Error(`no input in ${html}`);
  return tag;
}

function renderField(props: ComponentProps<typeof TextField>): string {
  return render(TextField as never, { props: props as never }).body;
}

describe("TextField", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "TextField.svelte" });
    expect(warnings).toEqual([]);
  });

  describe("accessibility and markup", () => {
    it("renders a native text input wearing gp-field by default", () => {
      const html = renderField({ ariaLabel: "Branch filter", value: "main" });
      const tag = inputTag(html);
      expect(tag).toContain('type="text"');
      expect(tag).toContain('class="gp-field"');
      expect(tag).toContain('value="main"');
      expect(tag).toContain('aria-label="Branch filter"');
      expect(html).not.toContain("<label");
    });

    it("binds a visible <label for> to the input id and omits redundant aria-label", () => {
      const html = renderField({ label: "Worktree path", id: "wt-path" });
      expect(html).toMatch(/<label\b[^>]*for="wt-path"[^>]*>\s*Worktree path\s*<\/label>/);
      expect(inputTag(html)).toContain('id="wt-path"');
      expect(inputTag(html)).not.toContain("aria-label=");
    });

    it("generates a collision-free id via $props.id() when id is omitted", () => {
      const html = renderField({ label: "New branch" });
      const forId = /<label[^>]*for="(text-field-[^"]+)"/.exec(html)?.[1];
      expect(forId).toBeTruthy();
      expect(inputTag(html)).toContain(`id="${forId}"`);
      expect(source).toMatch(/const uid = \$props\.id\(\);/);
    });

    it("renders requirement indicators (Required / Optional)", () => {
      const req = renderField({ label: "Path", requirement: "required", required: true });
      expect(req).toContain(">Required</span>");
      expect(inputTag(req)).toMatch(/\srequired(\s|=|>)/);
      const opt = renderField({ label: "Branch", requirement: "optional" });
      expect(opt).toContain(">Optional</span>");
    });

    it("connects description and error via aria-describedby and sets aria-invalid", () => {
      const html = renderField({
        label: "Worktree path",
        id: "wt",
        description: "Absolute directory path on disk",
        error: "Path already exists",
      });
      const tag = inputTag(html);
      expect(tag).toContain('aria-invalid="true"');
      expect(tag).toContain('aria-describedby="wt-description wt-error"');
      expect(html).toContain('id="wt-description"');
      expect(html).toContain('id="wt-error"');
      expect(html).toContain('role="alert"');
    });

    it("supports testId, size, type, disabled, and unstyled variants", () => {
      const html = renderField({
        ariaLabel: "API key",
        type: "password",
        size: "sm",
        testId: "api-key",
        disabled: true,
        unstyled: true,
        class: "custom-input",
      });
      const tag = inputTag(html);
      expect(tag).toContain('type="password"');
      expect(tag).toContain('data-size="sm"');
      expect(tag).toContain('data-testid="api-key"');
      expect(tag).toMatch(/\sdisabled(\s|=|>)/);
      expect(tag).toContain('class="custom-input"');
      expect(tag).not.toContain("gp-field");
    });

    it("rejects a TextField with neither label nor ariaLabel at compile time", () => {
      // @ts-expect-error a text field with no accessible name is a type error
      const unnamed: ComponentProps<typeof TextField> = { placeholder: "Missing label" };
      const named: ComponentProps<typeof TextField> = { ariaLabel: "Filter" };
      const labelled: ComponentProps<typeof TextField> = { label: "Path" };
      expect([unnamed, named, labelled]).toHaveLength(3);
    });
  });

  describe("tokens", () => {
    it("carries no literal palette color, hex, z-index, radius, or duration", () => {
      expect(source).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgb\(|\b(?:zinc|slate|gray|amber|rose|emerald|sky)-\d|\bz-\[|\bz-\d+\b|rounded-\[|text-\[\d+px\]|\bduration-\d|\b\d+ms\b/);
    });
  });
});
