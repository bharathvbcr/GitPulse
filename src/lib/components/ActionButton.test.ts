import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { ComponentProps } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ActionButton from "./ActionButton.svelte";
import { stripMarkupComments, stripMarkupTags } from "../dom/markupText";
import { accessibleOptionProps } from "../ui/a11y";

const source = readFileSync(new URL("./ActionButton.svelte", import.meta.url), "utf8");

/** Extracts the opening `<button ...>` tag from rendered SSR HTML. */
function buttonTag(html: string): string {
  const tag = /<button\b[^>]*>/.exec(html)?.[0];
  if (!tag) throw new Error(`no button in ${html}`);
  return tag;
}

/**
 * Computes the simplified AccName of a rendered `<button>`:
 * `aria-label` when present, otherwise normalized text content inside `<button>`.
 */
function accessibleName(html: string): string {
  const clean = stripMarkupComments(html);
  const tag = buttonTag(clean);
  const ariaLabel = /\baria-label="([^"]*)"/.exec(tag)?.[1];
  if (ariaLabel !== undefined) return ariaLabel.replace(/\s+/g, " ").trim();
  const contentStart = clean.indexOf(tag) + tag.length;
  const closeStart = clean.indexOf("</button>", contentStart);
  const rawInner = closeStart === -1 ? clean.slice(contentStart) : clean.slice(contentStart, closeStart);
  return stripMarkupTags(rawInner).replace(/\s+/g, " ").trim();
}

describe("ActionButton", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "ActionButton.svelte" });
    expect(warnings).toEqual([]);
  });

  describe("accessible names and SC 2.5.3 compliance", () => {
    it("names an icon-only button via required ariaLabel and wraps gp-icon-btn", () => {
      const html = render(ActionButton, {
        props: { variant: "icon", ariaLabel: "Refresh repository", size: "md", testId: "refresh-btn" },
      }).body;
      const tag = buttonTag(html);
      expect(tag).toContain('type="button"');
      expect(tag).toContain('class="gp-icon-btn"');
      expect(tag).toContain('data-size="md"');
      expect(tag).toContain('data-testid="refresh-btn"');
      expect(tag).toContain('aria-label="Refresh repository"');
      expect(accessibleName(html)).toBe("Refresh repository");
    });

    it("renders visible label + trailing sr-only context with no aria-label (Technique G208)", () => {
      const html = render(ActionButton, {
        props: {
          size: "sm",
          label: "Copy prompt",
          srContext: "for health agent",
          testId: "health-copy-prompt",
        },
      }).body;
      const tag = buttonTag(html);
      expect(tag).toContain('class="gp-btn"');
      expect(tag).toContain('data-size="sm"');
      expect(tag).not.toContain("aria-label=");
      expect(html).toContain('<span class="sr-only"> for health agent</span>');
      expect(accessibleName(html)).toBe("Copy prompt for health agent");
    });

    it("uses sr-only sm:not-sr-only for responsive labels to prevent Common Failure F111", () => {
      const html = render(ActionButton, {
        props: {
          size: "sm",
          label: "Turns",
          srContext: "checkpoints",
          hideLabelBelow: "sm",
          testId: "diff-turns-toggle",
        },
      }).body;
      expect(buttonTag(html)).not.toContain("aria-label=");
      expect(stripMarkupComments(html)).toContain('<span class="sr-only sm:not-sr-only">Turns</span>');
      expect(html).not.toContain("hidden sm:inline");
      expect(accessibleName(html)).toBe("Turns checkpoints");
    });

    it("combines sr-only label with visible tally so icon+count buttons include the tally in their name", () => {
      const withCount = render(ActionButton, {
        props: {
          variant: "icon",
          label: "Archive",
          hideLabelBelow: "always",
          tally: 34,
          tallyClass: "tally",
          testId: "task-archive-button",
        },
      }).body;
      expect(buttonTag(withCount)).toContain('class="gp-icon-btn"');
      expect(buttonTag(withCount)).not.toContain("aria-label=");
      expect(withCount).toContain('<span class="tally">34</span>');
      expect(accessibleName(withCount)).toBe("Archive 34");

      const empty = render(ActionButton, {
        props: {
          variant: "icon",
          label: "Archive",
          hideLabelBelow: "always",
          tally: undefined,
          tallyClass: "tally",
        },
      }).body;
      expect(empty).not.toContain('class="tally"');
      expect(accessibleName(empty)).toBe("Archive");
    });

    it("supports unstyled metric buttons with label-before-tally visual order and optional srContext", () => {
      const counted = render(ActionButton, {
        props: {
          variant: "unstyled",
          class: "metric attention",
          label: "Conflicts",
          labelClass: "metric-label",
          tally: 2,
          tallyTag: "strong",
          testId: "status-metric-conflicts",
        },
      }).body;
      expect(buttonTag(counted)).toContain('class="metric attention"');
      expect(buttonTag(counted)).not.toContain("gp-btn");
      expect(buttonTag(counted)).not.toContain("aria-label=");
      expect(stripMarkupComments(counted)).toContain('<span class="metric-label">Conflicts</span>');
      expect(counted).toContain("<strong>2</strong>");
      expect(accessibleName(counted)).toBe("Conflicts 2");

      const unknown = render(ActionButton, {
        props: {
          variant: "unstyled",
          class: "metric unknown",
          label: "Changed",
          labelClass: "metric-label",
          tally: "—",
          tallyTag: "strong",
          srContext: "unknown",
        },
      }).body;
      expect(accessibleName(unknown)).toBe("Changed — unknown");
    });

    it("maps gp-btn data-variant and gp-icon-btn data-tone attributes", () => {
      const primary = render(ActionButton, {
        props: { variant: "primary", size: "md", label: "Save" },
      }).body;
      expect(buttonTag(primary)).toContain('class="gp-btn"');
      expect(buttonTag(primary)).toContain('data-variant="primary"');

      const dangerIcon = render(ActionButton, {
        props: { variant: "icon", tone: "danger", ariaLabel: "Delete" },
      }).body;
      expect(buttonTag(dangerIcon)).toContain('class="gp-icon-btn"');
      expect(buttonTag(dangerIcon)).toContain('data-tone="danger"');
    });

    it("rejects conflicting ariaLabel with label or tally and rejects unnamed buttons at compile time", () => {
      // @ts-expect-error ariaLabel is disallowed when label is provided (SC 2.5.3)
      const both: ComponentProps<typeof ActionButton> = { label: "Turns", ariaLabel: "Turn checkpoints" };
      // @ts-expect-error ariaLabel is disallowed when tally is provided (SC 2.5.3)
      const tallyWithAria: ComponentProps<typeof ActionButton> = { ariaLabel: "Archive", tally: 5 };
      // @ts-expect-error a button with neither label nor ariaLabel is a type error
      const unnamed: ComponentProps<typeof ActionButton> = { variant: "icon" };
      const validLabel: ComponentProps<typeof ActionButton> = { label: "Turns", srContext: "checkpoints" };
      const validIcon: ComponentProps<typeof ActionButton> = { variant: "icon", ariaLabel: "Refresh" };
      expect([both, tallyWithAria, unnamed, validLabel, validIcon]).toHaveLength(5);
    });
  });

  describe("tokens", () => {
    it("carries no literal palette color, hex, z-index, radius or duration", () => {
      expect(source).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgb\(|\b(?:zinc|slate|gray|amber|rose|emerald|sky)-\d|\bz-\[|\bz-\d+\b|rounded-\[|text-\[\d+px\]|\bduration-\d|\b\d+ms\b|transition/);
    });
  });
});

describe("accessibleOptionProps", () => {
  it("emits valid listbox option semantics without aria-label or aria-describedby (Technique G211)", () => {
    const props = accessibleOptionProps({ id: "cp-option-0", selected: true, disabled: false });
    expect(props).toEqual({
      id: "cp-option-0",
      type: "button",
      role: "option",
      tabindex: -1,
      "aria-selected": true,
      "aria-disabled": false,
      "data-highlighted": "true",
    });
    expect("aria-label" in props).toBe(false);
    expect("aria-describedby" in props).toBe(false);
  });

  it("supports disabled state and optional data-testid", () => {
    const props = accessibleOptionProps({
      id: "cp-option-2",
      selected: false,
      disabled: true,
      testId: "palette-option-2",
    });
    expect(props["aria-selected"]).toBe(false);
    expect(props["aria-disabled"]).toBe(true);
    expect(props["data-highlighted"]).toBe("false");
    expect(props["data-testid"]).toBe("palette-option-2");
  });
});
