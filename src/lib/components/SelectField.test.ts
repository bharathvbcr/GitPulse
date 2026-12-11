import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { ComponentProps } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import SelectField from "./SelectField.svelte";

const source = readFileSync(new URL("./SelectField.svelte", import.meta.url), "utf8");

function selectTag(html: string): string {
  const tag = /<select\b[^>]*>/.exec(html)?.[0];
  if (!tag) throw new Error(`no select in ${html}`);
  return tag;
}

function renderField(props: ComponentProps<typeof SelectField>): string {
  return render(SelectField as never, { props: props as never }).body;
}

describe("SelectField", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "SelectField.svelte" });
    expect(warnings).toEqual([]);
  });

  describe("accessibility and markup", () => {
    it("renders a native select wearing gp-select with options", () => {
      const html = renderField({
        ariaLabel: "Default new tab",
        value: "shell",
        options: [
          { value: "shell", label: "Shell" },
          { value: "claude", label: "Claude" },
        ],
      });
      const tag = selectTag(html);
      expect(tag).toContain('class="gp-select"');
      expect(tag).toContain('aria-label="Default new tab"');
      expect(html).toContain("<option");
      expect(html).toContain(">Shell</option>");
      expect(html).not.toContain("<label");
    });

    it("binds a visible <label for> to the select id and generates id via $props.id()", () => {
      const html = renderField({
        label: "Default new tab",
        options: [{ value: "shell", label: "Shell" }],
      });
      const forId = /<label[^>]*for="(select-field-[^"]+)"/.exec(html)?.[1];
      expect(forId).toBeTruthy();
      expect(selectTag(html)).toContain(`id="${forId}"`);
      expect(selectTag(html)).not.toContain("aria-label=");
      expect(source).toMatch(/const uid = \$props\.id\(\);/);
    });

    it("connects description and error via aria-describedby and sets aria-invalid", () => {
      const html = renderField({
        label: "Model",
        id: "model",
        description: "Used for new agent sessions",
        error: "Selection required",
        options: [{ value: "", label: "Choose…" }],
      });
      const tag = selectTag(html);
      expect(tag).toContain('aria-invalid="true"');
      expect(tag).toContain('aria-describedby="model-description model-error"');
      expect(html).toContain('role="alert"');
    });

    it("rejects a SelectField with neither label nor ariaLabel at compile time", () => {
      // @ts-expect-error a select field with no accessible name is a type error
      const unnamed: ComponentProps<typeof SelectField> = { value: "a" };
      const named: ComponentProps<typeof SelectField> = { ariaLabel: "Mode", value: "a" };
      const labelled: ComponentProps<typeof SelectField> = { label: "Mode", value: "a" };
      expect([unnamed, named, labelled]).toHaveLength(3);
    });
  });

  describe("tokens", () => {
    it("carries no literal palette color, hex, z-index, radius, or duration", () => {
      expect(source).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgb\(|\b(?:zinc|slate|gray|amber|rose|emerald|sky)-\d|\bz-\[|\bz-\d+\b|rounded-\[|text-\[\d+px\]|\bduration-\d|\b\d+ms\b/);
    });
  });
});
