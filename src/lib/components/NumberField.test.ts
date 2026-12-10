import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { ComponentProps } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import NumberField from "./NumberField.svelte";

const source = readFileSync(new URL("./NumberField.svelte", import.meta.url), "utf8");

function inputTag(html: string): string {
  const tag = /<input\b[^>]*type="number"[^>]*>/.exec(html)?.[0];
  if (!tag) throw new Error(`no number input in ${html}`);
  return tag;
}

function renderField(props: ComponentProps<typeof NumberField>): string {
  return render(NumberField as never, { props: props as never }).body;
}

describe("NumberField", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "NumberField.svelte" });
    expect(warnings).toEqual([]);
  });

  describe("accessibility and markup", () => {
    it("renders a native number input wearing gp-field with min, max, and step", () => {
      const html = renderField({
        ariaLabel: "Shell scrollback",
        min: 500,
        max: 50000,
        step: 100,
        value: 5000,
        size: "sm",
      });
      const tag = inputTag(html);
      expect(tag).toContain('class="gp-field"');
      expect(tag).toContain('aria-label="Shell scrollback"');
      expect(tag).toContain('min="500"');
      expect(tag).toContain('max="50000"');
      expect(tag).toContain('step="100"');
      expect(tag).toContain('value="5000"');
      expect(tag).toContain('data-size="sm"');
      expect(html).not.toContain("<label");
    });

    it("binds a visible <label for> to a $props.id() generated id", () => {
      const html = renderField({ label: "Shell scrollback", value: 5000 });
      const forId = /<label[^>]*for="(number-field-[^"]+)"/.exec(html)?.[1];
      expect(forId).toBeTruthy();
      expect(inputTag(html)).toContain(`id="${forId}"`);
      expect(inputTag(html)).not.toContain("aria-label=");
      expect(source).toMatch(/const uid = \$props\.id\(\);/);
    });

    it("connects description and error via aria-describedby and sets aria-invalid", () => {
      const html = renderField({
        label: "Max agents",
        id: "max-agents",
        description: "Between 1 and 16",
        error: "Must be at least 1",
        value: 0,
      });
      const tag = inputTag(html);
      expect(tag).toContain('aria-invalid="true"');
      expect(tag).toContain('aria-describedby="max-agents-description max-agents-error"');
      expect(html).toContain('role="alert"');
    });

    it("rejects a NumberField with neither label nor ariaLabel at compile time", () => {
      // @ts-expect-error a number field with no accessible name is a type error
      const unnamed: ComponentProps<typeof NumberField> = { value: 10 };
      const named: ComponentProps<typeof NumberField> = { ariaLabel: "Limit", value: 10 };
      const labelled: ComponentProps<typeof NumberField> = { label: "Limit", value: 10 };
      expect([unnamed, named, labelled]).toHaveLength(3);
    });
  });

  describe("tokens", () => {
    it("carries no literal palette color, hex, z-index, radius, or duration", () => {
      expect(source).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgb\(|\b(?:zinc|slate|gray|amber|rose|emerald|sky)-\d|\bz-\[|\bz-\d+\b|rounded-\[|text-\[\d+px\]|\bduration-\d|\b\d+ms\b/);
    });
  });
});
