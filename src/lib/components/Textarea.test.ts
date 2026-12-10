import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { ComponentProps } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import Textarea from "./Textarea.svelte";

const source = readFileSync(new URL("./Textarea.svelte", import.meta.url), "utf8");

/** The `<textarea>` start tag of a rendered Textarea. */
function textareaTag(html: string): string {
  const tag = /<textarea\b[^>]*>/.exec(html)?.[0];
  if (!tag) throw new Error(`no textarea in ${html}`);
  return tag;
}

describe("Textarea", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "Textarea.svelte" });
    expect(warnings).toEqual([]);
  });

  describe("accessibility and label association", () => {
    it("binds a visible <label for> to the native <textarea> using the supplied id", () => {
      const html = render(Textarea, {
        props: { label: "Release notes", id: "notes" },
      }).body;
      expect(html).toMatch(/<label\b[^>]*for="notes"[^>]*>Release notes<\/label>/);
      expect(html).not.toContain('class="sr-only"');
      const tag = textareaTag(html);
      expect(tag).toContain('id="notes"');
      expect(tag).toContain("gp-field");
      expect(tag).toContain("gp-field-multi");
    });

    it("generates a deterministic id from $props.id() when none is passed", () => {
      const html = render(Textarea, { props: { label: "Notes" } }).body;
      const forId = /<label[^>]*for="(textarea-[^"]+)"/.exec(html)?.[1];
      expect(forId).toBeTruthy();
      expect(textareaTag(html)).toContain(`id="${forId}"`);
      expect(source).toMatch(/const uid = \$props\.id\(\);/);
    });

    it("hides the label visually with .sr-only when visuallyHidden is true while keeping <label for> bound", () => {
      const html = render(Textarea, {
        props: { label: "Message to thread", id: "reply", visuallyHidden: true, class: "flex-1" },
      }).body;
      expect(html).toMatch(/<label\b[^>]*for="reply"[^>]*class="sr-only"[^>]*>Message to thread<\/label>/);
      expect(html).not.toContain("<div");
      const tag = textareaTag(html);
      expect(tag).toContain('id="reply"');
      expect(tag).toContain("gp-field gp-field-multi flex-1");
    });

    it("links optional description text via aria-describedby and merges caller aria-describedby", () => {
      const html = render(Textarea, {
        props: {
          label: "Summary",
          id: "sum",
          description: "One line per item.",
          "aria-describedby": "extra-hint",
        },
      }).body;
      expect(html).toContain('id="sum-description"');
      expect(html).toContain("One line per item.");
      expect(textareaTag(html)).toContain('aria-describedby="extra-hint sum-description"');
    });

    it("omits aria-describedby when no description or aria-describedby is passed", () => {
      const html = render(Textarea, { props: { label: "Plain" } }).body;
      expect(textareaTag(html)).not.toContain("aria-describedby");
    });

    it("requires a label prop at compile time", () => {
      // @ts-expect-error label is required on Textarea
      const missing: ComponentProps<typeof Textarea> = { placeholder: "no label" };
      const valid: ComponentProps<typeof Textarea> = { label: "Comment" };
      expect([missing, valid]).toHaveLength(2);
    });
  });

  describe("forwarded attributes", () => {
    it("forwards native textarea attributes and testId", () => {
      const html = render(Textarea, {
        props: {
          label: "Config JSON",
          visuallyHidden: true,
          rows: 6,
          readonly: true,
          disabled: true,
          placeholder: "Paste JSON…",
          spellcheck: false,
          testId: "config-import-textarea",
          class: "w-full font-mono text-micro",
        },
      }).body;
      const tag = textareaTag(html);
      expect(tag).toContain('rows="6"');
      expect(tag).toMatch(/\sreadonly(\s|=|>)/);
      expect(tag).toMatch(/\sdisabled(\s|=|>)/);
      expect(tag).toContain('placeholder="Paste JSON…"');
      expect(tag).toContain('spellcheck="false"');
      expect(tag).toContain('data-testid="config-import-textarea"');
      expect(tag).toContain("gp-field gp-field-multi w-full font-mono text-micro");
    });
  });

  describe("tokens", () => {
    it("carries no literal palette color, hex, z-index, radius or duration", () => {
      expect(source).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgb\(|\b(?:zinc|slate|gray|amber|rose|emerald|sky)-\d|\bz-\[|\bz-\d+\b|rounded-\[|text-\[\d+px\]|\bduration-\d|\b\d+ms\b|transition/);
    });
  });
});
