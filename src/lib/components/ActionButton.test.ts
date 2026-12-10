import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { createRawSnippet, type ComponentProps } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ActionButton, { computeAriaLabel } from "./ActionButton.svelte";

const source = readFileSync(new URL("./ActionButton.svelte", import.meta.url), "utf8");

function buttonTag(html: string): string {
  const tag = /<button\b[^>]*>/.exec(html)?.[0];
  if (!tag) throw new Error(`no button in ${html}`);
  return tag;
}

describe("ActionButton", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "ActionButton.svelte" });
    expect(warnings).toEqual([]);
  });

  describe("computeAriaLabel", () => {
    it("omits aria-label for a plain labeled button per Technique G211", () => {
      expect(computeAriaLabel({ label: "Copy prompt" })).toBeUndefined();
      expect(computeAriaLabel({ label: "Copy prompt", accessibleContext: "   " })).toBeUndefined();
    });

    it("leads with the visible label when badge or accessibleContext is provided per Technique G208", () => {
      expect(computeAriaLabel({ label: "Turns", accessibleContext: "checkpoints" })).toBe("Turns checkpoints");
      expect(computeAriaLabel({ label: "Changed", badge: "12" })).toBe("Changed 12");
      expect(computeAriaLabel({ label: "Changed", badge: "—", accessibleContext: "Unknown" })).toBe("Changed — Unknown");
    });

    it("composes icon-only aria-label with optional badge and badgeLabel", () => {
      expect(computeAriaLabel({ ariaLabel: "Open Diagnostics" })).toBe("Open Diagnostics");
      expect(computeAriaLabel({ ariaLabel: "Open Diagnostics", badge: "3" })).toBe("Open Diagnostics 3");
      expect(computeAriaLabel({ ariaLabel: "Open Diagnostics", badge: "3", badgeLabel: "errors recorded" })).toBe(
        "Open Diagnostics 3 errors recorded",
      );
    });
  });

  describe("compile-time prop constraints", () => {
    it("enforces discriminated union rules on label and ariaLabel", () => {
      // @ts-expect-error neither label nor ariaLabel is invalid
      const unnamed: ComponentProps<typeof ActionButton> = { disabled: true };

      // @ts-expect-error overriding visible label with free-form ariaLabel is invalid
      const conflicting: ComponentProps<typeof ActionButton> = { label: "Turns", ariaLabel: "Turn checkpoints" };

      // @ts-expect-error raw aria-label attribute is disallowed
      const rawAria: ComponentProps<typeof ActionButton> = { label: "Turns", "aria-label": "Turn checkpoints" };

      // @ts-expect-error icon-only button cannot take accessibleContext
      const iconWithContext: ComponentProps<typeof ActionButton> = {
        ariaLabel: "Open Diagnostics",
        accessibleContext: "extra",
      };

      const validLabeled: ComponentProps<typeof ActionButton> = { label: "Save" };
      const validLabeledContext: ComponentProps<typeof ActionButton> = {
        label: "Turns",
        accessibleContext: "checkpoints",
      };
      const validLabeledBadge: ComponentProps<typeof ActionButton> = {
        label: "Changed",
        badge: "12",
      };
      const validIconOnly: ComponentProps<typeof ActionButton> = {
        ariaLabel: "Open Diagnostics",
        badge: "5",
        badgeLabel: "errors recorded",
      };

      expect([
        unnamed,
        conflicting,
        rawAria,
        iconWithContext,
        validLabeled,
        validLabeledContext,
        validLabeledBadge,
        validIconOnly,
      ]).toHaveLength(8);
    });
  });

  describe("rendered markup and attributes", () => {
    it("renders a labeled gp-btn without aria-label when no context or badge is passed", () => {
      const html = render(ActionButton, { props: { label: "Copy prompt", size: "sm", variant: "primary" } }).body;
      const tag = buttonTag(html);
      expect(tag).toContain('type="button"');
      expect(tag).toContain('class="gp-btn"');
      expect(tag).toContain('data-size="sm"');
      expect(tag).toContain('data-variant="primary"');
      expect(tag).not.toContain("aria-label=");
      expect(html).toContain("<span>Copy prompt</span>");
    });

    it("renders a labeled button with visible-label-first aria-label when accessibleContext is passed", () => {
      const html = render(ActionButton, {
        props: {
          label: "Turns",
          labelClass: "hidden sm:inline",
          accessibleContext: "checkpoints",
          size: "sm",
          "aria-pressed": true,
        },
      }).body;
      const tag = buttonTag(html);
      expect(tag).toContain('aria-label="Turns checkpoints"');
      expect(tag).toContain('aria-pressed="true"');
      expect(html).toContain('<span class="hidden sm:inline">Turns</span>');
    });

    it("renders an icon-only gp-icon-btn with aria-hidden icon and badge in aria-label", () => {
      const icon = createRawSnippet(() => ({ render: () => "<svg data-test-icon></svg>" }));
      const html = render(ActionButton, {
        props: {
          ariaLabel: "Open Diagnostics",
          badge: "99+",
          badgeLabel: "errors recorded",
          badgeTitle: "120 errors recorded",
          badgeClass: "badge-pill",
          "data-waylode-protected": "true",
          "data-testid": "diag-btn",
          icon,
        },
      }).body;
      const tag = buttonTag(html);
      expect(tag).toContain('class="gp-icon-btn"');
      expect(tag).toContain('aria-label="Open Diagnostics 99+ errors recorded"');
      expect(tag).toContain('data-waylode-protected="true"');
      expect(tag).toContain('data-testid="diag-btn"');
      expect(html).toContain('aria-hidden="true"><svg data-test-icon></svg>');
      expect(html).toContain('<span class="badge-pill" title="120 errors recorded">99+</span>');
    });

    it("supports unstyled buttons with labelGroupClass and trailingIcon", () => {
      const trailingIcon = createRawSnippet(() => ({ render: () => "<svg data-chevron></svg>" }));
      const html = render(ActionButton, {
        props: {
          unstyled: true,
          class: "repository",
          label: "Waylode",
          accessibleContext: "Choose repository",
          "aria-expanded": false,
          trailingIcon,
        },
      }).body;
      const tag = buttonTag(html);
      expect(tag).toContain('class="repository"');
      expect(tag).not.toContain("gp-btn");
      expect(tag).toContain('aria-label="Waylode Choose repository"');
      expect(tag).toContain('aria-expanded="false"');
      expect(html).toContain('aria-hidden="true"><svg data-chevron></svg>');
    });
  });
});
