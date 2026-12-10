import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { ComponentProps } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TextAreaField from "./TextAreaField.svelte";

const source = readFileSync(new URL("./TextAreaField.svelte", import.meta.url), "utf8");

function textareaTag(html: string): string {
  const tag = /<textarea\b[^>]*>/.exec(html)?.[0];
  if (!tag) throw new Error(`no textarea in ${html}`);
  return tag;
}

function renderField(props: ComponentProps<typeof TextAreaField>): string {
  return render(TextAreaField as never, { props: props as never }).body;
}

describe("TextAreaField", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "TextAreaField.svelte" });
    expect(warnings).toEqual([]);
  });

  describe("accessibility and markup", () => {
    it("renders a native textarea wearing gp-field-multi by default", () => {
      const html = renderField({ ariaLabel: "Import profile JSON", rows: 4, value: "{}" });
      const tag = textareaTag(html);
      expect(tag).toContain('class="gp-field-multi"');
      expect(tag).toContain('aria-label="Import profile JSON"');
      expect(tag).toContain('rows="4"');
      expect(html).toContain(">{}</textarea>");
      expect(html).not.toContain("<label");
    });

    it("binds a visible <label for> to a $props.id() generated id", () => {
      const html = renderField({ label: "Import JSON", rows: 4 });
      const forId = /<label[^>]*for="(textarea-field-[^"]+)"/.exec(html)?.[1];
      expect(forId).toBeTruthy();
      expect(textareaTag(html)).toContain(`id="${forId}"`);
      expect(textareaTag(html)).not.toContain("aria-label=");
      expect(source).toMatch(/const uid = \$props\.id\(\);/);
    });

    it("connects description and error via aria-describedby and sets aria-invalid", () => {
      const html = renderField({
        label: "Description",
        id: "desc",
        description: "Markdown is supported",
        error: "Too long",
      });
      const tag = textareaTag(html);
      expect(tag).toContain('aria-invalid="true"');
      expect(tag).toContain('aria-describedby="desc-description desc-error"');
      expect(html).toContain('role="alert"');
    });

    it("rejects a TextAreaField with neither label nor ariaLabel at compile time", () => {
      // @ts-expect-error a textarea field with no accessible name is a type error
      const unnamed: ComponentProps<typeof TextAreaField> = { rows: 3 };
      const named: ComponentProps<typeof TextAreaField> = { ariaLabel: "Notes", rows: 3 };
      const labelled: ComponentProps<typeof TextAreaField> = { label: "Notes", rows: 3 };
      expect([unnamed, named, labelled]).toHaveLength(3);
    });
  });

  describe("tokens", () => {
    it("carries no literal palette color, hex, z-index, radius, or duration", () => {
      expect(source).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgb\(|\b(?:zinc|slate|gray|amber|rose|emerald|sky)-\d|\bz-\[|\bz-\d+\b|rounded-\[|text-\[\d+px\]|\bduration-\d|\b\d+ms\b/);
    });
  });
});
