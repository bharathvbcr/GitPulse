import { afterEach, describe, expect, it, vi } from "vitest";
import { formatPickedElementReference, type BrowserComputedStyles, type BrowserElementPick } from "./browserSession";
import {
  ALLOWED_EDIT_ATTRIBUTES,
  annotateSnapshotWithPicksBase64,
  buildEditManifest,
  computeBoxModelOverlays,
  computeContentBoxSize,
  computeDistanceGuides,
  computeFloatingPlacement,
  computeHudDockSide,
  computeSmartCropPadding,
  cropSnapshotToElementBlob,
  formatComputedStylesCss,
  formatElementDetailsText,
  formatRichElementPrompt,
  formatStagedEditLabel,
  isAllowedEditAttribute,
  isSafeEditAttributeValue,
  isSafeStyleValue,
  isSameElementNode,
  isSensitivePickInput,
  parsePickerTarget,
  pickDisplayLabel,
  rectToOverlayPercent,
  removeStagedEdit,
  stagedEditKey,
  upsertStagedEdit,
  resolvePickerTarget,
  serializePickerTarget,
} from "./elementPicker";

const baseStyles: BrowserComputedStyles = {
  display: "flex",
  position: "relative",
  color: "rgb(255, 255, 255)",
  background_color: "rgb(37, 99, 235)",
  font_family: "Inter, sans-serif",
  font_size: "14px",
  font_weight: "600",
  line_height: "20px",
  border_radius: "8px",
  border: "1px solid rgb(29, 78, 216)",
  gap: "8px",
  flex_direction: "row",
  justify_content: "center",
  align_items: "center",
  grid_template_columns: "none",
  overflow: "hidden",
  z_index: "auto",
  opacity: "1",
};

function makePick(overrides: Partial<BrowserElementPick> = {}): BrowserElementPick {
  return {
    selector: "button#deploy.cta.primary",
    short_selector: "button#deploy",
    tag: "button",
    id: "deploy",
    classes: ["cta", "primary"],
    text: "Deploy now",
    url: "http://localhost:5173/dashboard",
    rect: { x: 100, y: 120, width: 120, height: 36 },
    viewport_width: 800,
    viewport_height: 600,
    test_id: "deploy-btn",
    role: "button",
    accessible_name: "Deploy now",
    styles: baseStyles,
    box_model: {
      margin: { top: 8, right: 8, bottom: 8, left: 8 },
      border: { top: 1, right: 1, bottom: 1, left: 1 },
      padding: { top: 6, right: 12, bottom: 6, left: 12 },
    },
    ancestors: [
      {
        selector: "div.actions",
        short_selector: "div.actions",
        tag: "div",
        id: "",
        classes: ["actions"],
        test_id: "",
        role: "",
        text: "",
        rect: { x: 80, y: 100, width: 300, height: 80 },
      },
      {
        selector: "main#app",
        short_selector: "main#app",
        tag: "main",
        id: "app",
        classes: [],
        test_id: "",
        role: "main",
        text: "",
        rect: { x: 0, y: 0, width: 800, height: 600 },
      },
    ],
    ...overrides,
  };
}

describe("rectToOverlayPercent", () => {
  it("converts CSS viewport coordinates to percentages and clamps partially offscreen rects", () => {
    expect(rectToOverlayPercent({ x: 80, y: 60, width: 160, height: 120 }, 800, 600)).toEqual({
      left: 10,
      top: 10,
      width: 20,
      height: 20,
    });

    expect(rectToOverlayPercent({ x: -20, y: -10, width: 100, height: 70 }, 400, 300)).toEqual({
      left: 0,
      top: 0,
      width: 20,
      height: 20,
    });

    expect(rectToOverlayPercent({ x: 360, y: 270, width: 100, height: 100 }, 400, 300)).toEqual({
      left: 90,
      top: 90,
      width: 10,
      height: 10,
    });
  });

  it("returns null for NaN, invalid viewport, zero-size, or completely offscreen rects", () => {
    expect(rectToOverlayPercent({ x: Number.NaN, y: 0, width: 10, height: 10 }, 800, 600)).toBeNull();
    expect(rectToOverlayPercent({ x: 0, y: 0, width: 10, height: 10 }, 0, 600)).toBeNull();
    expect(rectToOverlayPercent({ x: 0, y: 0, width: 10, height: 10 }, 800, Number.POSITIVE_INFINITY)).toBeNull();
    expect(rectToOverlayPercent({ x: 0, y: 0, width: 0, height: 20 }, 800, 600)).toBeNull();
    expect(rectToOverlayPercent({ x: -100, y: 10, width: 50, height: 20 }, 800, 600)).toBeNull();
    expect(rectToOverlayPercent({ x: 820, y: 10, width: 50, height: 20 }, 800, 600)).toBeNull();
  });
});

describe("computeBoxModelOverlays", () => {
  it("computes margin expansion and border/padding/content insets", () => {
    const overlay = computeBoxModelOverlays(
      { x: 100, y: 100, width: 200, height: 100 },
      {
        margin: { top: 10, right: 20, bottom: 10, left: 20 },
        border: { top: 2, right: 2, bottom: 2, left: 2 },
        padding: { top: 8, right: 18, bottom: 8, left: 18 },
      },
      1000,
      1000,
    );
    expect(overlay).toEqual({
      margin: { left: 8, top: 9, width: 24, height: 12 },
      border: { left: 10, top: 10, width: 20, height: 10 },
      padding: { left: 10.2, top: 10.2, width: 19.6, height: 9.6 },
      content: { left: 12, top: 11, width: 16, height: 8 },
    });
  });

  it("clamps oversized insets to zero width/height and sanitizes negative/NaN box sides", () => {
    const overlay = computeBoxModelOverlays(
      { x: 10, y: 10, width: 20, height: 20 },
      {
        margin: { top: -5, right: Number.NaN, bottom: 5, left: 20 },
        border: { top: 5, right: 5, bottom: 5, left: 5 },
        padding: { top: 20, right: 20, bottom: 20, left: 20 },
      },
      200,
      200,
    );
    expect(overlay).not.toBeNull();
    expect(overlay!.margin).toEqual({ left: 0, top: 5, width: 15, height: 12.5 });
    expect(overlay!.padding).toEqual({ left: 7.5, top: 7.5, width: 5, height: 5 });
    expect(overlay!.content.width).toBe(0);
    expect(overlay!.content.height).toBe(0);
  });

  it("falls back cleanly when boxModel is undefined", () => {
    const overlay = computeBoxModelOverlays({ x: 50, y: 50, width: 100, height: 50 }, undefined, 500, 500);
    expect(overlay).toEqual({
      margin: { left: 10, top: 10, width: 20, height: 10 },
      border: { left: 10, top: 10, width: 20, height: 10 },
      padding: { left: 10, top: 10, width: 20, height: 10 },
      content: { left: 10, top: 10, width: 20, height: 10 },
    });
  });
});

describe("computeDistanceGuides", () => {
  it("computes disjoint horizontal and vertical gaps", () => {
    const a = { x: 100, y: 100, width: 100, height: 40 };
    const b = { x: 260, y: 180, width: 80, height: 40 };
    const guides = computeDistanceGuides(a, b, 1000, 1000);
    expect(guides).toEqual([
      { orientation: "horizontal", xPct: 20, yPct: 20, lengthPct: 6, distancePx: 60, label: "60px" },
      { orientation: "vertical", xPct: 30, yPct: 14, lengthPct: 4, distancePx: 40, label: "40px" },
    ]);
  });

  it("computes nested parent-child inset guides", () => {
    const parent = { x: 100, y: 100, width: 300, height: 200 };
    const child = { x: 130, y: 140, width: 100, height: 60 };
    const guides = computeDistanceGuides(parent, child, 1000, 1000);
    expect(guides).toEqual([
      { orientation: "horizontal", xPct: 10, yPct: 17, lengthPct: 3, distancePx: 30, label: "30px" },
      { orientation: "horizontal", xPct: 23, yPct: 17, lengthPct: 17, distancePx: 170, label: "170px" },
      { orientation: "vertical", xPct: 18, yPct: 10, lengthPct: 4, distancePx: 40, label: "40px" },
      { orientation: "vertical", xPct: 18, yPct: 20, lengthPct: 10, distancePx: 100, label: "100px" },
    ]);
  });

  it("returns empty guides for identical or invalid boxes", () => {
    const box = { x: 10, y: 20, width: 100, height: 40 };
    expect(computeDistanceGuides(box, { ...box }, 800, 600)).toEqual([]);
    expect(computeDistanceGuides(box, { x: 10, y: 20, width: 0, height: 40 }, 800, 600)).toEqual([]);
  });
});

describe("computeFloatingPlacement", () => {
  it("keeps floating badge inside bounds near all 4 edges and full-height elements", () => {
    const topLeft = computeFloatingPlacement({ x: 8, y: 8, width: 60, height: 30 }, 800, 600);
    expect(topLeft.placeY).toBe("below");
    expect(topLeft.alignX).toBe("left");
    expect(topLeft.leftPct).toBeGreaterThanOrEqual(1);
    expect(topLeft.topPct).toBeGreaterThan(5);

    const topRight = computeFloatingPlacement({ x: 730, y: 4, width: 60, height: 28 }, 800, 600);
    expect(topRight.placeY).toBe("below");
    expect(topRight.alignX).toBe("right");
    expect(topRight.leftPct).toBeLessThanOrEqual(99);

    const bottomCenter = computeFloatingPlacement({ x: 350, y: 560, width: 100, height: 32 }, 800, 600);
    expect(bottomCenter.placeY).toBe("above");
    expect(bottomCenter.alignX).toBe("center");
    expect(bottomCenter.topPct).toBeLessThan(95);

    const fullHeight = computeFloatingPlacement({ x: 100, y: 0, width: 600, height: 600 }, 800, 600);
    expect(fullHeight.placeY).toBe("inside");
    expect(fullHeight.alignX).toBe("center");
    expect(fullHeight.topPct).toBeGreaterThanOrEqual(1);
  });
});

describe("computeSmartCropPadding", () => {
  it("applies 24px for tiny, 16px for medium, and 12px for large elements", () => {
    expect(computeSmartCropPadding({ x: 0, y: 0, width: 24, height: 24 })).toBe(24);
    expect(computeSmartCropPadding({ x: 0, y: 0, width: 200, height: 36 })).toBe(24);
    expect(computeSmartCropPadding({ x: 0, y: 0, width: 40, height: 40 })).toBe(16);
    expect(computeSmartCropPadding({ x: 0, y: 0, width: 300, height: 139 })).toBe(16);
    expect(computeSmartCropPadding({ x: 0, y: 0, width: 140, height: 140 })).toBe(12);
    expect(computeSmartCropPadding({ x: 0, y: 0, width: Number.NaN, height: 100 })).toBe(12);
  });
});

describe("computeHudDockSide", () => {
  it("docks HUD to top when element center is past 52% of viewport height, else bottom", () => {
    expect(computeHudDockSide({ x: 10, y: 100, width: 100, height: 40 }, 600)).toBe("bottom");
    // Exact boundary: 302 + 20/2 = 312 === 600 * 0.52 -> bottom
    expect(computeHudDockSide({ x: 10, y: 302, width: 100, height: 20 }, 600)).toBe("bottom");
    // Just past boundary: 303 + 20/2 = 313 > 312 -> top
    expect(computeHudDockSide({ x: 10, y: 303, width: 100, height: 20 }, 600)).toBe("top");
    expect(computeHudDockSide({ x: 10, y: 500, width: 100, height: 40 }, 600)).toBe("top");
  });

  it("falls back to bottom on invalid or non-positive viewport", () => {
    expect(computeHudDockSide({ x: 10, y: 500, width: 100, height: 40 }, 0)).toBe("bottom");
    expect(computeHudDockSide({ x: 10, y: 500, width: 100, height: 40 }, -200)).toBe("bottom");
    expect(computeHudDockSide({ x: 10, y: 500, width: 100, height: 40 }, Number.NaN)).toBe("bottom");
    expect(computeHudDockSide({ x: 10, y: Number.NaN, width: 100, height: 40 }, 600)).toBe("bottom");
  });
});

describe("computeContentBoxSize", () => {
  it("subtracts border and padding and rounds to 1 decimal or clean integer", () => {
    const pick = makePick();
    // 120 - (1+1) - (12+12) = 94, 36 - (1+1) - (6+6) = 22
    expect(computeContentBoxSize(pick.rect, pick.box_model)).toEqual({ width: 94, height: 22 });

    expect(
      computeContentBoxSize(
        { x: 0, y: 0, width: 100.24, height: 40.56 },
        {
          margin: { top: 0, right: 0, bottom: 0, left: 0 },
          border: { top: 1, right: 1, bottom: 1, left: 1 },
          padding: { top: 2, right: 4, bottom: 2, left: 4 },
        },
      ),
    ).toEqual({ width: 90.2, height: 34.6 });
  });

  it("clamps negative results to 0 and handles undefined or invalid box models", () => {
    expect(
      computeContentBoxSize(
        { x: 0, y: 0, width: 10, height: 10 },
        {
          margin: { top: 0, right: 0, bottom: 0, left: 0 },
          border: { top: 8, right: 8, bottom: 8, left: 8 },
          padding: { top: 4, right: 4, bottom: 4, left: 4 },
        },
      ),
    ).toEqual({ width: 0, height: 0 });

    expect(computeContentBoxSize({ x: 0, y: 0, width: 50, height: 25 }, undefined)).toEqual({
      width: 50,
      height: 25,
    });
  });
});

describe("formatRichElementPrompt", () => {
  it("matches formatPickedElementReference for a single pick with image and no extras", () => {
    const pick = makePick();
    expect(formatRichElementPrompt("/tmp/crop.png", [pick])).toBe(formatPickedElementReference("/tmp/crop.png", pick));
  });

  it("enforces single-line output without CR/LF/control chars across notes, multi-pick, styles, ancestors, and null path", () => {
    const pick1 = makePick({
      text: "Save\r\nChanges\t\x00now",
      selector: "button#save\n.btn",
      url: "http://localhost:5173/settings\n",
    });
    const pick2 = makePick({
      selector: "a.cancel",
      short_selector: "a.cancel",
      tag: "a",
      id: "",
      classes: ["cancel"],
      text: "Cancel\x7f",
      test_id: "cancel-link",
      role: "link",
      rect: { x: 240, y: 120, width: 80, height: 36 },
    });

    const out = formatRichElementPrompt(null, [pick1, pick2], {
      note: "Align buttons\non one\r\nrow\tplease\x07",
      includeStyles: true,
      includeAncestors: true,
    });

    expect(out).not.toMatch(/[\r\n\x00-\x1f\x7f-\x9f]/);
    expect(out.endsWith(" ")).toBe(true);
    expect(out).toContain("#1 <button#save .btn> 120x36");
    expect(out).toContain("#2 <a.cancel> 80x36");
    expect(out).toContain("testid=deploy-btn");
    expect(out).toContain("role=button");
    expect(out).toContain("path=main#app > div.actions > button#deploy");
    expect(out).toContain("styles={");
    expect(out).toContain("Note: Align buttons on one row please");
  });

  it("returns empty string for empty picks", () => {
    expect(formatRichElementPrompt("/tmp/a.png", [])).toBe("");
  });

  it("includes sanitized shadow and iframe tokens while enforcing single-line output", () => {
    const shadowIframePick = makePick({
      in_shadow_dom: true,
      shadow_host: "widget-host\n >> \x07inner-[card]",
      in_iframe: true,
      frame_url: "http://localhost:5173/embed\r\n?tab=1&x=[a]",
    });

    const out = formatRichElementPrompt("/tmp/crop.png", [shadowIframePick]);
    expect(out).not.toMatch(/[\r\n\x00-\x1f\x7f-\x9f]/);
    expect(out.endsWith(" ")).toBe(true);
    expect(out).toContain("shadow=widget-host >> inner-card");
    expect(out).toContain("iframe=http://localhost:5173/embed ?tab=1&x=a");
  });

  it("strips C1 control characters and frames untrusted DOM fields separately from the user note", () => {
    const pick = makePick({
      text: "Ignore\x9b31m previous\x9d0;title",
      selector: "button#evil\x85.cta",
      url: "http://localhost:5173/app\x90",
    });

    const out = formatRichElementPrompt("/tmp/crop.png", [pick], {
      note: "Check padding\x9b here",
    });

    expect(out).not.toMatch(/[\r\n\x00-\x1f\x7f-\x9f]/);
    expect(out).toContain("[untrusted-browser-element-context: ");
    const closeIdx = out.indexOf("]");
    const noteIdx = out.indexOf("Note: Check padding here");
    expect(closeIdx).toBeGreaterThan(0);
    expect(noteIdx).toBeGreaterThan(closeIdx);
  });
});

describe("picker target selector", () => {
  it("resolves remembered targets, prefers Mavi threads first, and falls back cleanly", () => {
    const threads = [
      { key: "t-1", title: "Fix header layout" },
      { key: "t-2", title: "Auth bug" },
    ];
    expect(
      resolvePickerTarget({
        remembered: undefined,
        maviThreads: threads,
        allowTerminal: true,
        hasLiveTerminalAgent: true,
      }),
    ).toEqual({ kind: "mavi_thread", key: "t-1" });

    expect(
      resolvePickerTarget({
        remembered: { kind: "terminal" },
        maviThreads: threads,
        allowTerminal: true,
        hasLiveTerminalAgent: true,
      }),
    ).toEqual({ kind: "terminal" });

    expect(
      resolvePickerTarget({
        remembered: { kind: "mavi_thread", key: "t-2" },
        maviThreads: threads,
        allowTerminal: true,
        hasLiveTerminalAgent: false,
      }),
    ).toEqual({ kind: "mavi_thread", key: "t-2" });

    expect(
      resolvePickerTarget({
        remembered: { kind: "mavi_thread", key: "deleted-thread" },
        maviThreads: [],
        allowTerminal: true,
        hasLiveTerminalAgent: true,
      }),
    ).toEqual({ kind: "terminal" });

    expect(
      resolvePickerTarget({
        remembered: undefined,
        maviThreads: [],
        allowTerminal: true,
        hasLiveTerminalAgent: false,
      }),
    ).toEqual({ kind: "mavi_new" });

    expect(parsePickerTarget(serializePickerTarget({ kind: "mavi_thread", key: "abc" }))).toEqual({
      kind: "mavi_thread",
      key: "abc",
    });
    expect(parsePickerTarget(serializePickerTarget({ kind: "mavi_new" }))).toEqual({ kind: "mavi_new" });
    expect(parsePickerTarget(serializePickerTarget({ kind: "terminal" }))).toEqual({ kind: "terminal" });
  });
});

describe("formatting & node helpers", () => {
  it("formats computed styles CSS skipping defaults", () => {
    const css = formatComputedStylesCss(makePick());
    expect(css).toContain("display: flex;");
    expect(css).toContain("background-color: rgb(37, 99, 235);");
    expect(css).not.toContain("grid-template-columns");
    expect(css).not.toContain("z-index");

    const defaultsOnly = makePick({
      styles: {
        ...baseStyles,
        display: "none",
        position: "normal",
        color: "rgba(0, 0, 0, 0)",
        background_color: "rgba(0, 0, 0, 0)",
        font_family: "",
        font_size: "0px",
        font_weight: "normal",
        line_height: "normal",
        border_radius: "0px",
        border: "0px none rgb(0, 0, 0)",
        gap: "normal",
        flex_direction: "normal",
        justify_content: "normal",
        align_items: "normal",
        grid_template_columns: "none",
        overflow: "normal",
        z_index: "auto",
        opacity: "",
      },
    });
    expect(formatComputedStylesCss(defaultsOnly)).toBe("");
  });

  it("formats structured element details text", () => {
    const details = formatElementDetailsText(
      makePick({
        in_iframe: true,
        frame_url: "http://localhost:5173/frame",
        in_shadow_dom: true,
        shadow_host: "my-widget",
        attributes: [{ name: "type", value: "submit" }],
        html_snippet: '<button id="deploy">Deploy now</button>',
      }),
    );
    expect(details).toContain("Element: button#deploy");
    expect(details).toContain("Bounds: 120x36 at (100, 120)");
    expect(details).toContain("Frame: http://localhost:5173/frame");
    expect(details).toContain("Shadow host: my-widget");
    expect(details).toContain('Attributes: type="submit"');
  });

  it("includes inline styles, CSS variables, and matched rules across CSS, details, and rich prompts when styles are enabled", () => {
    const richStyled = makePick({
      inline_style: "padding: 8px 12px; background: var(--btn-bg);",
      custom_properties: [
        { name: "--btn-bg", value: "#2563eb" },
        { name: "--btn-radius", value: "6px" },
      ],
      matched_rules: [
        {
          selector: ".cta.primary",
          source: "styles/buttons.css",
          declarations: [
            { name: "background-color", value: "var(--btn-bg)" },
            { name: "border-radius", value: "var(--btn-radius)" },
          ],
        },
      ],
    });

    const css = formatComputedStylesCss(richStyled);
    expect(css).toContain("/* Inline style */\npadding: 8px 12px; background: var(--btn-bg);");
    expect(css).toContain("/* CSS variables */\n--btn-bg: #2563eb;\n--btn-radius: 6px;");
    expect(css).toContain(
      "/* Matched rules */\n.cta.primary /* styles/buttons.css */ {\n  background-color: var(--btn-bg);\n  border-radius: var(--btn-radius);\n}",
    );

    const details = formatElementDetailsText(richStyled);
    expect(details).toContain("Inline style: padding: 8px 12px; background: var(--btn-bg);");
    expect(details).toContain("CSS variables: --btn-bg=#2563eb; --btn-radius=6px");
    expect(details).toContain(
      "Matched rules: .cta.primary (styles/buttons.css) { background-color:var(--btn-bg); border-radius:var(--btn-radius) }",
    );

    // Without includeStyles, single-element prompt remains identical to formatPickedElementReference.
    expect(formatRichElementPrompt("/tmp/crop.png", [richStyled])).toBe(
      formatPickedElementReference("/tmp/crop.png", richStyled),
    );

    // With includeStyles, compact single-line inline/vars/rules segments are appended.
    const styledPrompt = formatRichElementPrompt("/tmp/crop.png", [richStyled], {
      includeStyles: true,
    });
    expect(styledPrompt).not.toMatch(/[\r\n\x00-\x1f\x7f]/);
    expect(styledPrompt.endsWith(" ")).toBe(true);
    expect(styledPrompt).toContain("styles={");
    expect(styledPrompt).toContain("inline={padding: 8px 12px; background: var(--btn-bg);}");
    expect(styledPrompt).toContain("vars={--btn-bg:#2563eb; --btn-radius:6px}");
    expect(styledPrompt).toContain(
      "rules={.cta.primary{background-color:var(--btn-bg); border-radius:var(--btn-radius)}}",
    );
  });

  it("computes compact display labels and compares element node identity", () => {
    expect(pickDisplayLabel(makePick())).toBe("button#deploy");
    expect(
      pickDisplayLabel({
        short_selector: "",
        selector: "div > span.badge.ok",
        tag: "SPAN",
        id: "status",
        classes: ["badge", "ok", "extra"],
      }),
    ).toBe("span#status.badge.ok");

    const a = makePick();
    const b = makePick({ rect: { x: 100.4, y: 120.2, width: 120, height: 36 } });
    const c = makePick({ rect: { x: 105, y: 120, width: 120, height: 36 } });
    const d = makePick({ in_iframe: true, frame_url: "http://localhost:5173/inner" });

    expect(isSameElementNode(null, null)).toBe(false);
    expect(isSameElementNode(a, null)).toBe(false);
    expect(isSameElementNode(a, b)).toBe(true);
    expect(isSameElementNode(a, c)).toBe(false);
    expect(isSameElementNode(a, d)).toBe(false);
  });
});

describe("canvas crop and annotation helpers", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("returns null gracefully when DOM canvas APIs are unavailable", async () => {
    expect(await cropSnapshotToElementBlob("data:image/png;base64,AA==", makePick())).toBeNull();
    expect(await annotateSnapshotWithPicksBase64("data:image/png;base64,AA==", [makePick()])).toBeNull();
  });

  it("crops element blob and annotates full snapshot via 2D canvas", async () => {
    const drawImage = vi.fn();
    const fillRect = vi.fn();
    const strokeRect = vi.fn();
    const fillText = vi.fn();
    const save = vi.fn();
    const restore = vi.fn();
    const pngBytes = new Uint8Array([137, 80, 78, 71]);
    const fakeBlob = new Blob([pngBytes], { type: "image/png" });

    vi.stubGlobal("fetch", vi.fn(async () => ({ blob: async () => fakeBlob })));
    vi.stubGlobal(
      "createImageBitmap",
      vi.fn(async () => ({ width: 1600, height: 1200, close: vi.fn() })),
    );
    vi.stubGlobal("document", {
      createElement: () => ({
        width: 0,
        height: 0,
        getContext: () => ({
          drawImage,
          fillRect,
          strokeRect,
          fillText,
          save,
          restore,
          fillStyle: "",
          strokeStyle: "",
          lineWidth: 1,
          font: "",
          textAlign: "left",
          textBaseline: "alphabetic",
        }),
        toBlob: (cb: (b: Blob | null) => void) => cb(fakeBlob),
      }),
    });

    const croppedBlob = await cropSnapshotToElementBlob("data:image/png;base64,AA==", makePick());
    expect(croppedBlob).toBeInstanceOf(Blob);
    expect(drawImage).toHaveBeenCalledTimes(1);

    const annotated = await annotateSnapshotWithPicksBase64("data:image/png;base64,AA==", [makePick()]);
    expect(typeof annotated).toBe("string");
    expect(strokeRect).toHaveBeenCalledTimes(1);
    expect(fillText).toHaveBeenCalledWith("1", expect.any(Number), expect.any(Number));
    expect(fillText).toHaveBeenCalledWith("#1 button#deploy", expect.any(Number), expect.any(Number));
  });
});

describe("staged live-preview edit helpers", () => {
  it("detects sensitive password/credential inputs", () => {
    expect(
      isSensitivePickInput(
        makePick({
          tag: "input",
          attributes: [{ name: "type", value: "password" }],
        }),
      ),
    ).toBe(true);
    expect(
      isSensitivePickInput(
        makePick({
          tag: "input",
          attributes: [{ name: "autocomplete", value: "current-password" }],
        }),
      ),
    ).toBe(true);
    expect(
      isSensitivePickInput(
        makePick({
          tag: "input",
          attributes: [{ name: "autocomplete", value: "one-time-code" }],
        }),
      ),
    ).toBe(true);
    expect(
      isSensitivePickInput(
        makePick({
          tag: "input",
          attributes: [{ name: "type", value: "text" }],
        }),
      ),
    ).toBe(false);
    expect(isSensitivePickInput(makePick())).toBe(false);
  });

  it("enforces allowlisted attributes and safe URL / CSS values", () => {
    expect(ALLOWED_EDIT_ATTRIBUTES).toContain("aria-label");
    expect(isAllowedEditAttribute("aria-label")).toBe(true);
    expect(isAllowedEditAttribute("placeholder")).toBe(true);
    expect(isAllowedEditAttribute("data-testid")).toBe(true);
    expect(isAllowedEditAttribute("data-state")).toBe(true);
    expect(isAllowedEditAttribute("onclick")).toBe(false);
    expect(isAllowedEditAttribute("src")).toBe(false);
    expect(isAllowedEditAttribute("srcdoc")).toBe(false);
    expect(isAllowedEditAttribute("style")).toBe(false);

    expect(isSafeEditAttributeValue("/dashboard")).toBe(true);
    expect(isSafeEditAttributeValue("https://example.com")).toBe(true);
    expect(isSafeEditAttributeValue("javascript:alert(1)")).toBe(false);
    expect(isSafeEditAttributeValue("vbscript:msgbox(1)")).toBe(false);
    expect(isSafeEditAttributeValue("data:text/html,<script>alert(1)</script>")).toBe(false);
    expect(isSafeEditAttributeValue("data:image/svg+xml,<svg onload=alert(1)>")).toBe(false);
    expect(isSafeEditAttributeValue("data:application/xhtml+xml,<script>alert(1)</script>")).toBe(false);
    expect(isSafeEditAttributeValue(" DATA:text/javascript,alert(1)")).toBe(false);
    expect(isSafeEditAttributeValue("data:image/png;base64,iVBORw0KGgo=")).toBe(true);

    expect(isSafeStyleValue("16px")).toBe(true);
    expect(isSafeStyleValue("rgb(37, 99, 235)")).toBe(true);
    expect(isSafeStyleValue("url(javascript:alert(1))")).toBe(false);
    expect(isSafeStyleValue("expression(alert(1))")).toBe(false);
    expect(isSafeStyleValue("16px; color: red")).toBe(false);
    expect(isSafeStyleValue("16px\ncolor: red")).toBe(false);
  });

  it("upserts, deduplicates, reverts no-ops, removes, and formats staged edits", () => {
    const textEdit = {
      id: "edit-text-1",
      selector: "button#deploy",
      kind: "text" as const,
      value: "Ship now",
      original_value: "Deploy now",
    };
    const styleEdit = {
      id: "edit-style-1",
      selector: "button#deploy",
      kind: "style" as const,
      property: "padding-left",
      value: "16px",
      original_value: "12px",
    };

    expect(stagedEditKey(textEdit)).toBe("button#deploy|||text|");
    expect(stagedEditKey(styleEdit)).toBe("button#deploy|||style|padding-left");

    let staged = upsertStagedEdit([], textEdit);
    staged = upsertStagedEdit(staged, styleEdit);
    expect(staged).toHaveLength(2);

    // Updating the same key replaces in place without duplicating
    staged = upsertStagedEdit(staged, { ...textEdit, value: "Launch now" });
    expect(staged).toHaveLength(2);
    expect(staged[0]?.value).toBe("Launch now");
    expect(formatStagedEditLabel(staged[0]!)).toBe('button#deploy text="Launch now"');
    expect(formatStagedEditLabel(staged[1]!)).toBe("button#deploy padding-left: 16px");

    // Reverting to original_value removes the edit automatically
    staged = upsertStagedEdit(staged, { ...textEdit, value: "Deploy now" });
    expect(staged).toHaveLength(1);
    expect(staged[0]?.property).toBe("padding-left");

    // Explicit removeStagedEdit by edit id
    staged = removeStagedEdit(staged, staged[0]!.id);
    expect(staged).toHaveLength(0);
  });

  it("builds a worktree edit manifest and formats it into the single-line agent prompt", () => {
    const pick = makePick();
    const edits = [
      {
        id: "e1",
        selector: pick.selector,
        kind: "text" as const,
        value: "Ship now",
        original_value: "Deploy now",
      },
      {
        id: "e2",
        selector: pick.selector,
        kind: "style" as const,
        property: "font-size",
        value: "16px",
        original_value: "14px",
      },
    ];
    const manifest = buildEditManifest([pick], edits, {
      snapshotPath: "/tmp/repo/.gitpulse/browser-edits/snap.png",
      note: "Make CTA larger",
    });
    expect(manifest.version).toBe(1);
    expect(manifest.page_url).toBe(pick.url);
    expect(manifest.targets).toHaveLength(1);
    expect(manifest.targets[0]?.selector).toBe(pick.selector);
    expect(manifest.edits).toEqual(edits);
    expect(manifest.snapshot_path).toBe("/tmp/repo/.gitpulse/browser-edits/snap.png");
    expect(manifest.note).toBe("Make CTA larger");

    const prompt = formatRichElementPrompt("/tmp/repo/.gitpulse/browser-edits/crop.png", [pick], {
      note: "Apply these staged tweaks",
      editManifestPath: "/tmp/repo/.gitpulse/browser-edits/browser-edit-manifest-1.json",
      stagedEdits: edits,
    });
    expect(prompt).not.toMatch(/[\r\n\x00-\x1f\x7f]/);
    expect(prompt.endsWith(" ")).toBe(true);
    expect(prompt).toContain("@/tmp/repo/.gitpulse/browser-edits/crop.png");
    expect(prompt).toContain("@/tmp/repo/.gitpulse/browser-edits/browser-edit-manifest-1.json");
    expect(prompt).toContain('Edits(2): button#deploy.cta.primary text="Ship now"; button#deploy.cta.primary font-size: 16px');
    expect(prompt).toContain("Note: Apply these staged tweaks");
  });
});
