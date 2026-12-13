import { readdirSync, readFileSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * The macOS material has two rules that are easy to state and impossible to
 * see once they are broken, because breaking either costs frames rather than
 * pixels. A filter that cannot see anything renders exactly like one that can.
 *
 *  1. A dialog blurs ONCE. A `backdrop-filter` makes its element a backdrop
 *     ROOT, so a full-viewport scrim that blurs leaves the card inside it
 *     sampling the scrim's own flat wash — the card pays for a filter whose
 *     input is a solid colour. Verified in Chromium 148 with an `invert(1)`
 *     probe: a `translateZ(0)`, `isolation`, `contain: layout paint` or
 *     `will-change: transform` ancestor passes the backdrop through, while an
 *     ancestor with `backdrop-filter`, `opacity < 1` or `filter` cuts it off.
 *     So every scrim routes through `.gp-scrim`, which is the one place the
 *     Mac rule can turn the outer blur off.
 *
 *  2. Always-on CHROME carries no backdrop filter. Chrome is laid out beside
 *     and above the panes, never over them, so the only thing in its backdrop
 *     is the shell's own hue field — and blurring a smooth gradient returns
 *     the same gradient. Only float surfaces (menus, popovers, toasts, dialog
 *     cards), which do sit over commit rows and diffs, are filtered.
 *
 * Both are asserted against the source rather than a hand-kept list: the scrim
 * check discovers dialogs by finding the markup shape itself, so a new dialog
 * is covered the day it is written.
 */
const componentsDir = fileURLToPath(new URL("../src/lib/components/", import.meta.url));
const css = readFileSync(new URL("../src/app.css", import.meta.url), "utf8");
const cargoToml = readFileSync(new URL("../src-tauri/Cargo.toml", import.meta.url), "utf8");
const baseConf = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
const macConf = JSON.parse(
  readFileSync(new URL("../src-tauri/tauri.macos.conf.json", import.meta.url), "utf8"),
);

function svelteFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const child = join(dir, entry.name);
    if (entry.isDirectory()) return svelteFiles(child);
    return entry.name.endsWith(".svelte") ? [child] : [];
  });
}

/**
 * A full-screen plate, however it is spelled. Matching only `gp-scrim` would
 * make this suite unable to see the very thing it exists to forbid — a dialog
 * written with the raw utilities — and matching only the utilities went blind
 * the moment the eight existing dialogs adopted the class, which is how this
 * was found: four assertions below passed against zero scrims. The union is
 * the honest rule, because both spellings describe the same shape.
 */
const SCRIM_SHAPE = /class="([^"]*(?:\bgp-scrim\b|\bfixed\b[^"]*\binset-0\b)[^"]*)"/g;

const scrims = svelteFiles(componentsDir).flatMap((file) => {
  const source = readFileSync(file, "utf8");
  return [...source.matchAll(SCRIM_SHAPE)].map((match) => ({
    file: relative(componentsDir, file).split(sep).join("/"),
    classes: match[1],
  }));
});

describe("macOS material", () => {
  it("restores opaque tokens in light mode as well as dark mode for accessibility preferences", () => {
    const fallback = css.slice(css.indexOf("@media (prefers-reduced-transparency: reduce)"));
    expect(fallback).toMatch(/html\.macos,\s*html\.macos\.light\s*\{[^}]*--mac-fill-surface: rgb\(var\(--c-surface\)\)/);
  });

  it("finds the dialog scrims it is meant to be checking", () => {
    // A discovery test that discovers nothing passes every other assertion
    // below vacuously. Eight dialogs carry a scrim today.
    expect(scrims.length).toBeGreaterThanOrEqual(8);
  });

  it("routes every full-screen scrim through .gp-scrim", () => {
    const strays = scrims.filter((scrim) => !scrim.classes.includes("gp-scrim"));
    expect(strays.map((s) => `${s.file}: ${s.classes}`)).toEqual([]);
  });

  it("never re-adds a scrim blur beside the one .gp-scrim owns", () => {
    // `backdrop-blur-*` here would restore the double filter regardless of
    // what the Mac rule says, because a utility and the owner both apply.
    const doubled = scrims.filter((scrim) => /\bbackdrop-blur-/.test(scrim.classes));
    expect(doubled.map((s) => s.file)).toEqual([]);
  });

  it("turns the scrim's own filter off on macOS so the card is the only blur", () => {
    expect(css).toMatch(/html\.macos \.gp-scrim \{[^}]*backdrop-filter: none;/);
  });

  it("filters float surfaces only, never always-on chrome", () => {
    const supports = css.slice(css.indexOf("@supports ((backdrop-filter"));
    const filtered = [...supports.matchAll(/^ {2}(html\.macos [^{]+)\{([^}]*)\}/gm)]
      .filter(([, , body]) => /backdrop-filter: blur\(/.test(body))
      .map(([, selector]) => selector.trim());

    expect(filtered).toHaveLength(1);
    expect(filtered[0]).not.toContain(".gp-glass");

    /*
     * A float is a surface wearing a float shadow, and the tier is derived
     * from that rather than from a class list. Written as
     * `.gp-card.shadow-float` it named the dialogs and silently missed every
     * other float: the commit tooltip carries `shadow-pop`, and the toasts,
     * the coach mark and the go-to-line popover carry `shadow-float` without
     * `.gp-card`. The tooltip was reported as unreadably see-through — it was
     * the one float in the app compositing with no blur at all, which looks
     * identical to a blur that is working until you put content behind it.
     */
    const shadows = new Set<string>();
    for (const file of svelteFiles(componentsDir)) {
      const source = readFileSync(file, "utf8");
      for (const [, classes] of source.matchAll(/class="([^"]*)"/g)) {
        for (const token of classes.split(/\s+/)) {
          if (token === "shadow-float" || token === "shadow-pop") shadows.add(token);
        }
      }
    }
    expect(shadows.size).toBeGreaterThan(0);
    for (const shadow of shadows) {
      expect(filtered[0], `a ${shadow} surface floats over content with no blur`).toContain(
        `[class~="${shadow}"]`,
      );
    }
  });

  it("keeps the -webkit- prefix on every backdrop-filter it declares", () => {
    // WKWebView needed the prefix before Safari 18; the declarations are
    // authored in pairs so a missing -webkit- copy cannot ship.
    const declarations = [...css.matchAll(/^(\s*)(-webkit-)?backdrop-filter:/gm)];
    const unprefixed = declarations.filter(([, , prefix]) => !prefix).length;
    const prefixed = declarations.length - unprefixed;
    expect(prefixed).toBe(unprefixed);
  });

  it("drops the material entirely under reduced transparency and forced colours", () => {
    const query = css.slice(css.indexOf("@media (prefers-reduced-transparency: reduce)"));
    const block = query.slice(0, query.indexOf("\n}\n") + 3);
    for (const surface of [".gp-shell", ".gp-glass", ".gp-menu", ".gp-scrim", ".gp-liquid-tabs"]) {
      expect(block).toContain(surface);
    }
  });

  /*
   * WKWebView does not implement `prefers-reduced-transparency` (verified
   * 2026-11-09), so the media block above never fires for a user who switched
   * the system setting on. lib/ui/transparencyPreference.ts stamps
   * `html[data-transparency="reduced"]` from the native setting, and the block
   * after the media query is the same rules keyed on it. A media query and an
   * attribute cannot share a selector, so the two lists are pinned equal here,
   * rule for rule, the way motionPreference.test.ts pins the motion pair.
   */
  describe("reduced transparency has two triggers and needs both", () => {
    const ATTRIBUTE = '[data-transparency="reduced"]';
    const MEDIA = "@media (prefers-reduced-transparency: reduce), (prefers-contrast: more), (forced-colors: active)";

    interface Rule {
      selectors: string[];
      body: string;
    }

    interface MediaBlock {
      prelude: string;
      index: number;
      rules: Rule[];
    }

    /** Splits on commas that are not inside parentheses or brackets. */
    function topLevelSplit(selector: string): string[] {
      const parts: string[] = [];
      let depth = 0;
      let start = 0;
      for (let i = 0; i < selector.length; i += 1) {
        const ch = selector[i];
        if (ch === "(" || ch === "[") depth += 1;
        else if (ch === ")" || ch === "]") depth -= 1;
        else if (ch === "," && depth === 0) {
          parts.push(selector.slice(start, i));
          start = i + 1;
        }
      }
      parts.push(selector.slice(start));
      return parts.map((part) => part.trim().replace(/\s+/g, " "));
    }

    /** Every flat `selector { declarations }` rule in `text`, comments removed. */
    function rulesOf(text: string): Rule[] {
      const clean = text.replace(/\/\*[\s\S]*?\*\//g, "");
      return [...clean.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((match) => ({
        selectors: topLevelSplit(match[1]),
        body: match[2].trim().replace(/\s+/g, " "),
      }));
    }

    /** The body and end index of the balanced block that opens at the first `{` after `from`. */
    function blockAfter(source: string, from: number): { body: string; end: number } {
      const open = source.indexOf("{", from);
      let depth = 0;
      for (let i = open; i < source.length; i += 1) {
        if (source[i] === "{") depth += 1;
        if (source[i] === "}") {
          depth -= 1;
          if (depth === 0) return { body: source.slice(open + 1, i), end: i + 1 };
        }
      }
      throw new Error("unbalanced block");
    }

    /** Removes `@media ... { ... }` blocks so only top-level rules remain. */
    function stripMediaBlocks(source: string): string {
      let out = "";
      let i = 0;
      while (i < source.length) {
        const at = source.indexOf("@media", i);
        if (at === -1) {
          out += source.slice(i);
          break;
        }
        out += source.slice(i, at);
        const { end } = blockAfter(source, at);
        i = end;
      }
      return out;
    }

    const cleanCss = css.replace(/\/\*[\s\S]*?\*\//g, "");
    const reducedTransparencyBlocks: MediaBlock[] = [];
    for (const match of cleanCss.matchAll(/@media\s+([^{]+)\{/g)) {
      const prelude = match[1].trim().replace(/\s+/g, " ");
      if (!/\(\s*prefers-reduced-transparency\s*:\s*reduce\s*\)/.test(prelude)) continue;
      const index = match.index!;
      const { body } = blockAfter(cleanCss, index);
      reducedTransparencyBlocks.push({ prelude, index, rules: rulesOf(body) });
    }

    const mediaRules = reducedTransparencyBlocks[0]?.rules ?? [];
    const allMediaRules = reducedTransparencyBlocks.flatMap((block) => block.rules);
    const topLevelRules = rulesOf(stripMediaBlocks(cleanCss));
    const attributeRules = topLevelRules.filter((rule) =>
      rule.selectors.some((selector) => selector.includes(ATTRIBUTE) && selector.startsWith("html.macos")),
    );
    const allAttributeRules = topLevelRules.filter((rule) =>
      rule.selectors.some((selector) => /\[data-transparency~?="reduced"\]/.test(selector)),
    );

    /**
     * `html.macos …` / `html.macos.light …` gain the attribute on their html
     * compound; unanchored selectors like `.gp-block-chip` are scoped under
     * `html[data-transparency="reduced"]`.
     */
    function mirror(selector: string): string {
      if (/^html(\.macos(?:\.light)?)/.test(selector)) {
        return selector.replace(/^html(\.macos(?:\.light)?)/, `html$1${ATTRIBUTE}`);
      }
      if (/^html(?![\w-])/.test(selector)) {
        return selector.replace(/^html/, `html${ATTRIBUTE}`);
      }
      return `html${ATTRIBUTE} ${selector}`;
    }

    function normalizeAttributeSelector(selector: string): string {
      return selector.replace(/\[data-transparency~="reduced"\]/g, ATTRIBUTE);
    }

    it("finds every reduced-transparency media block it is meant to mirror", () => {
      // A parser that finds nothing would make the equality below vacuous.
      expect(css).toContain(MEDIA);
      expect(reducedTransparencyBlocks.length).toBeGreaterThanOrEqual(3);
      expect(mediaRules.length).toBeGreaterThanOrEqual(8);
      expect(allMediaRules.some((rule) => rule.selectors.includes(".gp-block-chip"))).toBe(true);
    });

    it("keys the same rules on the attribute, selector for selector and declaration for declaration", () => {
      expect(attributeRules).toEqual(
        mediaRules.map((rule) => ({ selectors: rule.selectors.map(mirror), body: rule.body })),
      );
    });

    it("mirrors every rule across every reduced-transparency media block in app.css", () => {
      for (const rule of allMediaRules) {
        for (const selector of rule.selectors) {
          const expected = mirror(selector);
          const matched = allAttributeRules.some(
            (attrRule) =>
              attrRule.body === rule.body &&
              attrRule.selectors.map(normalizeAttributeSelector).includes(expected),
          );
          expect(
            matched,
            `missing attribute mirror \`${expected} { ${rule.body} }\` for reduced-transparency media selector \`${selector}\``,
          ).toBe(true);
        }
      }
    });

    it("keeps the attribute block after the media block, so equal specificity resolves to the same answer", () => {
      expect(css.indexOf(ATTRIBUTE)).toBeGreaterThan(css.indexOf(MEDIA));
      const blockChipMedia = css.lastIndexOf(MEDIA);
      const blockChipMirror = css.indexOf(`html${ATTRIBUTE} .gp-block-chip`);
      expect(blockChipMirror).toBeGreaterThan(blockChipMedia);
    });

    it("clears the float blur for every surface that wears a float shadow, in both triggers", () => {
      // The blur rule filters by shadow tier, so the opt-out has to name the
      // same tier or a toast keeps its filter under Reduce Transparency.
      const floatOptOut = (rules: Rule[]) =>
        rules.find(
          (rule) =>
            rule.selectors.length === 1 &&
            rule.selectors[0].includes('[class~="shadow-float"]') &&
            rule.selectors[0].includes('[class~="shadow-pop"]'),
        );
      expect(floatOptOut(mediaRules)?.body).toContain("backdrop-filter: none;");
      expect(floatOptOut(attributeRules)?.body).toContain("backdrop-filter: none;");
    });

    it("never claims reduced for an unknown or standard reading", () => {
      // Only `reduced` selects the rules; `unknown` is stamped as itself so a
      // read that could not run never looks like the setting being on or off.
      expect(css).not.toMatch(/data-transparency="(?:unknown|standard)"/);
    });
  });

  it("gives every gp-btn variant its own fill, and lets only the secondary button wear the glass ladder", () => {
    // The glass ladder is an unlayered rule, which beats the layered utility
    // regardless of specificity: a primary, danger, success or ghost button
    // listed there would lose its own fill (ghost would become a grey pill).
    const ladder = css.match(/html\.macos :where\(([^{]*\.gp-keycap)\) \{\s*background-color: var\(--mac-fill-surface\);/)?.[1];
    expect(ladder, "the glass ladder rule is missing from app.css").toBeDefined();
    expect(ladder).toContain(".gp-btn:not([data-variant])");
    expect(ladder).toContain('.gp-btn[data-variant="secondary"]');
    for (const variant of ["primary", "danger", "success", "ghost"]) {
      expect(ladder, `${variant} must not be on the glass ladder`).not.toContain(`"${variant}"`);
    }
  });

  it("presses every gp-btn alias the same way", () => {
    // An alias missing from a press rule never pressed on macOS and never
    // stopped pressing under reduced motion. The success button is now only
    // `gp-btn[data-variant="success"]`, which `.gp-btn` already covers.
    // Three :active rules: the live press, and the reduced-motion twin on each trigger.
    const press = [...css.matchAll(/:is\(([^)]*\.gp-btn[^)]*)\)(?::active)/g)].map((match) => match[1]);
    expect(press.length).toBeGreaterThanOrEqual(3);
    for (const group of press) {
      for (const name of [".gp-btn", ".gp-btn-primary", ".gp-btn-danger", ".gp-icon-btn"]) {
        expect(group, `${name} missing from a press rule`).toContain(name);
      }
    }
  });

  /*
   * Native window transparency: three things that only work together.
   *
   * Tauri merges `tauri.macos.conf.json` over the base with JSON Merge Patch
   * (RFC 7396), which REPLACES arrays rather than merging them — so the macOS
   * file has to restate the whole `windows` entry, and every future edit to
   * the base window silently fails to reach macOS builds. That is the drift
   * this checks, by deriving the expected object instead of listing keys.
   */
  const MAC_ONLY_WINDOW_KEYS = ["backgroundColor", "transparent", "windowEffects"];

  it("restates the base window exactly, adding only the macOS-only keys", () => {
    const base = baseConf.app.windows[0];
    const mac = macConf.app.windows[0];
    expect(Object.keys(mac).filter((key) => !(key in base)).sort()).toEqual(
      [...MAC_ONLY_WINDOW_KEYS].sort(),
    );
    for (const [key, value] of Object.entries(base)) {
      expect(mac[key], `tauri.macos.conf.json drifted from the base window at "${key}"`).toEqual(
        value,
      );
    }
  });

  /*
   * WebView2-only window keys live in `tauri.windows.conf.json` and nowhere
   * else. `additionalBrowserArgs` is handed to the WebView2 builder alone:
   * tauri-runtime-wry applies it under `#[cfg(windows)]`
   * (framework/tauri-runtime-wry/src/lib.rs:4982-4985) and wry declares the
   * setter only for Windows (framework/wry/src/lib.rs:1781-1782, 1876-1878).
   * Under WKWebView or WebKitGTK it does nothing, and a Chromium GPU flag list
   * in a file those builds read reads as though their GPU path were tuned.
   * The Windows file restates the window for the same reason the macOS one
   * does: the merge replaces arrays.
   */
  const WINDOWS_ONLY_WINDOW_KEYS = ["additionalBrowserArgs"];
  const winConf = JSON.parse(
    readFileSync(new URL("../src-tauri/tauri.windows.conf.json", import.meta.url), "utf8"),
  );

  it("keeps WebView2-only window keys out of the base and macOS configs", () => {
    for (const key of WINDOWS_ONLY_WINDOW_KEYS) {
      for (const [name, conf] of [["tauri.conf.json", baseConf], ["tauri.macos.conf.json", macConf]] as const) {
        expect(
          key in conf.app.windows[0],
          `${name} sets "${key}", which only the Windows WebView2 builder reads`,
        ).toBe(false);
      }
    }
  });

  it("gives the Windows window the base window plus its WebView2-only keys", () => {
    const base = baseConf.app.windows[0];
    const win = winConf.app.windows[0];
    expect(winConf.app.windows).toHaveLength(1);
    expect(Object.keys(win).filter((key) => !(key in base)).sort()).toEqual(
      [...WINDOWS_ONLY_WINDOW_KEYS].sort(),
    );
    for (const [key, value] of Object.entries(base)) {
      expect(win[key], `tauri.windows.conf.json drifted from the base window at "${key}"`).toEqual(
        value,
      );
    }
    for (const key of WINDOWS_ONLY_WINDOW_KEYS) expect(win[key]).toBeTruthy();
    // What a Windows build sees, after the merge replaces the array.
    const merged = (mergePatch(baseConf, winConf) as { app: { windows: object[] } }).app.windows[0];
    expect(merged).toEqual(win);
  });

  /*
   * `tauri-build` re-derives, on EVERY platform it builds, the Cargo features
   * the config implies, and aborts when they differ from the ones declared on
   * the `[dependencies] tauri` entry. The manifest is one file for all
   * platforms; the config is not — Tauri merges `tauri.<platform>.conf.json`
   * over the base. So a feature-implying key that lives only in the macOS
   * override builds here and fails everywhere else, and a macOS `ci:local`
   * cannot see it: the first release to carry this feature died on the Linux
   * pre-flight with "remove the `macos-private-api` feature", before a single
   * platform had started building.
   *
   * The mapping mirrors tauri-utils' `AppConfig::features()`, and both entries
   * tauri-build checks are covered: `tauri` and its own `tauri-build`.
   * `tray-icon` is filtered out of both sides by tauri-build, so it never
   * participates.
   */
  type TauriAppConfig = {
    macOSPrivateApi?: boolean;
    security?: { assetProtocol?: { enable?: boolean }; pattern?: { use?: string } };
  };

  /** Every feature tauri-build manages, and the config key that implies it. */
  const IMPLIED_BY_CONFIG: Record<string, (app: TauriAppConfig) => boolean> = {
    "macos-private-api": (app) => app.macOSPrivateApi === true,
    "protocol-asset": (app) => app.security?.assetProtocol?.enable === true,
    isolation: (app) => app.security?.pattern?.use === "isolation",
  };

  /** Both entries tauri-build checks, and which features it manages on each. */
  const ALLOWLISTED_DEPENDENCIES = [
    {
      crate: "tauri",
      table: "dependencies",
      managed: ["macos-private-api", "protocol-asset", "isolation"],
    },
    { crate: "tauri-build", table: "build-dependencies", managed: ["isolation"] },
  ] as const;

  /** RFC 7396 JSON Merge Patch — the rule Tauri layers platform configs with. */
  function mergePatch(target: unknown, patch: unknown): unknown {
    if (patch === null || typeof patch !== "object" || Array.isArray(patch)) return patch;
    const merged: Record<string, unknown> =
      target !== null && typeof target === "object" && !Array.isArray(target)
        ? { ...(target as Record<string, unknown>) }
        : {};
    for (const [key, value] of Object.entries(patch)) {
      if (value === null) delete merged[key];
      else merged[key] = mergePatch(merged[key], value);
    }
    return merged;
  }

  /** The `app` config a build actually sees: base alone off macOS, merged on it. */
  function appConfigFor(platform: "other" | "macos"): TauriAppConfig {
    if (platform === "other") return baseConf.app;
    return (mergePatch(baseConf, macConf) as { app: TauriAppConfig }).app;
  }

  it("declares the tauri features that EVERY platform's config implies", () => {
    for (const { crate, table, managed } of ALLOWLISTED_DEPENDENCIES) {
      const entry = cargoToml.match(
        new RegExp(String.raw`^\[${table}\][\s\S]*?^${crate} = \{([^}]*)\}`, "m"),
      )?.[1];
      expect(entry, `no \`${crate}\` entry in [${table}]`).toBeTruthy();
      const declared = [
        ...(entry?.match(/features\s*=\s*\[([^\]]*)\]/)?.[1] ?? "").matchAll(/"([^"]+)"/g),
      ]
        .map((match) => match[1])
        .filter((feature) => (managed as readonly string[]).includes(feature))
        .sort();

      for (const platform of ["other", "macos"] as const) {
        const app = appConfigFor(platform);
        const implied = Object.entries(IMPLIED_BY_CONFIG)
          .filter(([feature, enabled]) => (managed as readonly string[]).includes(feature) && enabled(app))
          .map(([feature]) => feature)
          .sort();
        const source =
          platform === "macos" ? "tauri.conf.json ⊕ tauri.macos.conf.json" : "tauri.conf.json";
        expect(
          declared,
          `on ${platform === "macos" ? "macOS" : "Linux/Windows"} the config (${source}) implies ` +
            `[${implied}] for \`${crate}\` but [${table}] declares [${declared}]; tauri-build ` +
            `aborts the build wherever these differ, so a key like this belongs in the BASE config.`,
        ).toEqual(implied);
      }
    }
  });

  it("asks for transparency, the private API and a blur material together", () => {
    // Any one of the three alone is inert: without the feature the webview is
    // opaque, without `transparent` there is nothing to see through, and
    // without an effect there is nothing behind it but the desktop unblurred.
    expect(appConfigFor("macos").macOSPrivateApi).toBe(true);
    expect(macConf.app.windows[0].transparent).toBe(true);
    expect(macConf.app.windows[0].windowEffects.effects.length).toBeGreaterThan(0);
    // tauri-build reads the FIRST dependency table naming the crate and stops,
    // so this has to be the `[dependencies]` entry, not a target-scoped one.
    expect(cargoToml).toMatch(/^\[dependencies\][\s\S]*?^tauri = \{[^}]*macos-private-api/m);
  });

  /*
   * The webview has a backdrop of its own, behind the page and in front of the
   * native material: `WKWebView.underPageBackgroundColor`. wry clears it only
   * when a background colour is configured (`with_background_color` →
   * `setUnderPageBackgroundColor`); `transparent: true` alone never reaches it,
   * so it stays WebKit's appearance default, which is near-black in dark mode.
   * Every region WebKit has not painted — tiles discarded while the window was
   * inactive, occluded or on another Space and not yet repainted, and the edge
   * a rubber-banding root drags into view — shows that backdrop instead of the
   * material. That is the black patch over the chrome that stayed until the
   * pointer next repainted it.
   */
  function isFullyClear(color: unknown): boolean {
    if (typeof color === "string") return /^#(?:[0-9a-f]{3}0|[0-9a-f]{6}00)$/i.test(color);
    if (Array.isArray(color)) return color.length === 4 && color[3] === 0;
    if (color && typeof color === "object" && "alpha" in color) return color.alpha === 0;
    return false;
  }

  it("clears the webview's own backdrop on every transparent window", () => {
    expect(isFullyClear(macConf.app.windows[0].backgroundColor)).toBe(true);
    // The status window is built in Rust, so its colour is set there.
    const native = readFileSync(new URL("../src-tauri/src/desktop/popover.rs", import.meta.url), "utf8");
    const construction = native.slice(native.indexOf("fn ensure_window"), native.indexOf("fn keeps_popover"));
    expect(construction).toMatch(/\.background_color\(\s*(?:tauri::window::)?Color\(0,\s*0,\s*0,\s*0\)\s*\)/);
  });

  it("rejects the predicate's near misses", () => {
    expect(isFullyClear("#00000000")).toBe(true);
    expect(isFullyClear("#0000")).toBe(true);
    expect(isFullyClear([0, 0, 0, 0])).toBe(true);
    expect(isFullyClear({ red: 0, green: 0, blue: 0, alpha: 0 })).toBe(true);
    for (const opaque of [undefined, null, "", "#000000", "#000", "#00000001", "#000000ff", [0, 0, 0], [0, 0, 0, 1], { alpha: 255 }]) {
      expect(isFullyClear(opaque), JSON.stringify(opaque)).toBe(false);
    }
  });

  it("keeps the root from rubber-banding the webview's backdrop into view", () => {
    // A vertical swipe over the chrome rows (overflow-y hidden) chains to the
    // document, and an elastic root drags its top edge down to reveal what is
    // behind the page. With nothing to scroll, the bounce has no purpose.
    // The rule that makes the root transparent is the one that must stop it
    // bouncing: the two are one decision. Other `html.macos, body` rules
    // (fonts) are not it.
    const roots = [...css.matchAll(/html\.macos,\s*html\.macos body\s*\{([^}]*)\}/g)]
      .map((m) => m[1])
      .filter((body) => /background-color:\s*transparent/.test(body));
    expect(roots).toHaveLength(1);
    expect(roots[0]).toMatch(/overscroll-behavior:\s*none/);
  });

  it("also attaches the native material to the separately built status window", () => {
    // The main-window JSON cannot configure this lazy window. A transparent
    // status webview alone exposes the desktop without blurring it.
    const native = readFileSync(new URL("../src-tauri/src/desktop/popover.rs", import.meta.url), "utf8");
    const construction = native.slice(native.indexOf("fn ensure_window"), native.indexOf("fn keeps_popover"));
    expect(construction).toContain(".transparent(true)");
    expect(construction).toMatch(/\.effects\([\s\S]*?\.effect\(Effect::UnderWindowBackground\)/);
    expect(construction).toContain(".radius(18.0)");
    // macOS only, and not under `cfg(test)`: the crate's unit tests build this
    // window on the mock runtime, which has no NSWindow to apply a material to.
    // tests/native_status_material.rs checks the real material on AppKit.
    expect(construction).toContain('#[cfg(all(target_os = "macos", not(test)))]');
    expect(construction).toContain("height.clamp(100.0, MAX_HEIGHT)");
  });

  /*
   * A base plate inside a base plate is a repaint, not depth — free while both
   * were opaque, a visible darkening once neither is. The graph gutter is the
   * case that was reported. The exception is an OCCLUDER: a positioned element
   * sharing its parent's colour is covering content that scrolls under it, not
   * repainting the ground, so it has to stay filled.
   *
   * The exclusion list is derived rather than written down: every positioning
   * keyword that actually appears beside `bg-background` in a component must
   * be in it, so a new occluder idiom fails here instead of going transparent
   * in a view nobody screenshotted.
   */
  const POSITIONING = ["sticky", "absolute", "fixed"] as const;

  const nestedRule =
    css.match(
      /html\.macos\s+:where\(\[class~="bg-background"\]\)\s+:where\(\[class~="bg-background"\]\):not\(([^)]*)\)\s*\{([^}]*)\}/,
    ) ?? null;

  it("stops a base plate from repainting the base plate it sits in", () => {
    expect(nestedRule, "the nested bg-background rule is missing from app.css").not.toBeNull();
    expect(nestedRule?.[2]).toContain("background-color: transparent");
  });

  it("keeps every positioned occluder painted", () => {
    const used = new Set<string>();
    for (const file of svelteFiles(componentsDir)) {
      const source = readFileSync(file, "utf8");
      for (const [, classes] of source.matchAll(/class="([^"]*\bbg-background\b[^"]*)"/g)) {
        for (const keyword of POSITIONING) {
          if (new RegExp(`(^|[\\s:])${keyword}(\\s|$)`).test(classes)) used.add(keyword);
        }
      }
    }
    // If nothing is discovered the assertion below is vacuous; the diff's
    // sticky gutter means at least one occluder exists today.
    expect(used.size).toBeGreaterThan(0);
    for (const keyword of used) {
      expect(nestedRule?.[1], `an occluder uses "${keyword}" but the rule does not exempt it`)
        .toContain(`[class~="${keyword}"]`);
    }
  });

  it("turns every low-alpha base recess into a shade, and leaves the occluders alone", () => {
    /*
     * `bg-background/50` and `/60` are recesses — the base colour thinned
     * against the surface panel around them. Opaque that is a colour step;
     * translucent it is coverage, and coverage is what darkens a glass stack.
     * `/80` and `/90` are controls and floating fields, where covering what is
     * behind is the point, so they keep their fill.
     *
     * The band is derived from the components, so a new `/70` recess fails
     * here rather than compositing to a dark rectangle nobody screenshotted.
     */
    const RECESS_CEILING = 60;
    const alphas = new Set<number>();
    for (const file of svelteFiles(componentsDir)) {
      for (const [, alpha] of readFileSync(file, "utf8").matchAll(/bg-background\/(\d+)/g)) {
        alphas.add(Number(alpha));
      }
    }
    expect(alphas.size).toBeGreaterThan(0);

    const rule = css.match(
      /html\.macos\s+:where\(([^)]*bg-background\/[^)]*)\):not\([^)]*\)\s*\{([^}]*)\}/,
    );
    expect(rule?.[2], "the recess rule is missing or paints something else").toContain(
      "var(--mac-recess)",
    );
    for (const alpha of [...alphas].filter((a) => a <= RECESS_CEILING)) {
      expect(rule?.[1], `bg-background/${alpha} is a recess with no shade rule`).toContain(
        `[class~="bg-background/${alpha}"]`,
      );
    }
    for (const alpha of [...alphas].filter((a) => a > RECESS_CEILING)) {
      expect(rule?.[1], `bg-background/${alpha} covers on purpose and must keep its fill`).not.toContain(
        `[class~="bg-background/${alpha}"]`,
      );
    }
  });

  it("never fades an edge from a full-alpha surface colour", () => {
    // `from-background` is alpha 1, so an overflow cue becomes an opaque band
    // at the edge of a translucent pane; Tailwind's `to-transparent` is
    // `rgb(0 0 0 / 0)`, so the ramp also travels through black on light
    // themes. The shared cue owns the fade, and it is a mask on the scroller,
    // not a band painted in any colour: a painted band could match only one
    // of glass, surface and base, and read as a blank patch on the others.
    const strays: string[] = [];
    for (const file of svelteFiles(componentsDir)) {
      const source = readFileSync(file, "utf8");
      if (/\b(?:from|via|to)-(?:background|surface|surfaceHover)\b/.test(source)) {
        strays.push(relative(componentsDir, file).split(sep).join("/"));
      }
    }
    expect(strays).toEqual([]);
    expect(css).toMatch(/\[data-gp-fade\] \{[^}]*-webkit-mask-image: var\(--gp-fade-mask\)[^}]*\bmask-image: var\(--gp-fade-mask\)/);
    for (const token of ["x-start", "x-end", "x-both", "y-start", "y-end", "y-both"]) {
      expect(css).toMatch(new RegExp(`\\[data-gp-fade="${token}"\\] \\{[^}]*--gp-fade-mask: linear-gradient\\([^;]*transparent`));
    }
    // No overflow cue paints a colour, on any platform.
    expect(css).not.toMatch(/gp-edge-fade|--mac-edge-shade/);
    expect(css).toMatch(/@utility gp-scroll-cue \{/);
    expect(css).not.toMatch(/(?:@utility |\.)gp-scroll-cue(?:-y|-start|-end|-top|-bottom)?\s*\{[^}]*background/);
  });

  it("keeps a veil under the content so an unknown desktop cannot set the contrast", () => {
    // Measured over a pure white desktop: muted text held 4.74:1 at worst.
    // A fully clear shell would hand that number to the wallpaper.
    const veil = css.match(/--mac-shell-veil:\s*([\d.]+)/g) ?? [];
    expect(veil.length).toBe(2);
    for (const declaration of veil) {
      expect(Number(declaration.split(":")[1])).toBeGreaterThanOrEqual(0.4);
    }
    expect(css).toMatch(/background-color: rgb\(var\(--c-bg\) \/ var\(--mac-shell-veil\)\)/);
  });

  it("never covers a full-height pane with an opaque --c-bg plate", () => {
    /*
     * The token remapping only sees Tailwind `bg-background`. A local
     * `background: rgb(var(--c-bg))` on a pane-filling root paints over the
     * window material completely — which is how Resolve looked like the
     * rest of the app's liquid blur "did not work". Height 100% is the
     * pane shape; an alpha-less `--c-bg` is the cover. A field or overlay
     * that is not a pane does not match.
     */
    const strays: string[] = [];
    for (const file of svelteFiles(componentsDir)) {
      const source = readFileSync(file, "utf8");
      for (const [, selector, body] of source.matchAll(/([^{}]+)\{([^}]*)\}/g)) {
        if (!/height:\s*100%/.test(body)) continue;
        if (!/(?:^|;)\s*background(?:-color)?:\s*rgb\(\s*var\(--c-bg\)\s*\)\s*;/.test(body)) continue;
        strays.push(
          `${relative(componentsDir, file).split(sep).join("/")}: ${selector.trim()}`,
        );
      }
    }
    expect(strays).toEqual([]);
  });

  it("never paints an opaque glass-token fill that bypasses the macOS remap", () => {
    /*
     * Same cover as the pane plate, on any local rule: footers, menus,
     * dialogs that size with `top`/`bottom` instead of `height: 100%`,
     * and `var(--color-background)` which is authored as opaque `--c-bg`.
     * `html.macos` only remaps Tailwind `bg-*`. A slash-alpha fill is a
     * recess; an alpha-less token is a slab. The Save-task black bar was
     * this shape.
     */
    const opaqueToken =
      /(?:^|;)\s*background(?:-color)?:\s*rgb\(\s*var\(--c-(?:bg|surface|surface-hover)\)\s*\)\s*(?:;|$)/;
    const opaqueAlias =
      /(?:^|;)\s*background(?:-color)?:\s*var\(--color-(?:background|surface|surfaceHover)\)\s*(?:;|$)/;
    const strays: string[] = [];
    for (const file of svelteFiles(componentsDir)) {
      const source = readFileSync(file, "utf8");
      const styleStart = source.indexOf("<style");
      if (styleStart === -1) continue;
      const style = source.slice(styleStart);
      const rel = relative(componentsDir, file).split(sep).join("/");
      for (const [, selector, body] of style.matchAll(/([^{}]+)\{([^}]*)\}/g)) {
        if (!opaqueToken.test(body) && !opaqueAlias.test(body)) continue;
        strays.push(`${rel}: ${selector.trim()}`);
      }
    }
    expect(strays).toEqual([]);
  });

  it("never paints a flex-1 pane with a local opaque hex plate", () => {
    /*
     * Same cover as the `--c-bg` plate, spelled as a hex colour the token
     * remap cannot see. Map used `#141a25` / `#f8fafc` on `.code-map`.
     * A flex-1 or h-full root is the pane; 3- and 6-digit hex is opaque.
     * 4- and 8-digit hex already carry alpha, and chips are not panes.
     */
    const opaqueHex =
      /(?:^|;)\s*background(?:-color)?:\s*#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})\b/;
    const skip = new Set([
      "flex",
      "flex-col",
      "flex-row",
      "flex-1",
      "min-h-0",
      "min-w-0",
      "h-full",
      "w-full",
      "overflow-hidden",
      "overflow-auto",
      "relative",
      "absolute",
      "select-none",
      "select-text",
      "gp-view",
      "gp-glass",
      "gp-scroll",
      "gp-workspace",
    ]);
    const strays: string[] = [];
    for (const file of svelteFiles(componentsDir)) {
      const source = readFileSync(file, "utf8");
      const paneClasses = new Set<string>();
      for (const [, classes] of source.matchAll(/class="([^"]*)"/g)) {
        const tokens = classes.split(/\s+/).filter(Boolean);
        if (!tokens.includes("flex-1") && !tokens.includes("h-full")) continue;
        for (const token of tokens) {
          if (!/^[A-Za-z][\w-]*$/.test(token)) continue;
          if (token.startsWith("bg-") || token.startsWith("text-") || token.startsWith("font-")) continue;
          if (skip.has(token)) continue;
          paneClasses.add(token);
        }
      }
      const rel = relative(componentsDir, file).split(sep).join("/");
      for (const name of paneClasses) {
        const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
        const rule = new RegExp(`\\.${escaped}(?:\\.[\\w-]+)*\\s*\\{([^}]*)\\}`, "g");
        for (const match of source.matchAll(rule)) {
          if (opaqueHex.test(match[1])) strays.push(`${rel}: .${name}`);
        }
      }
    }
    expect([...new Set(strays)]).toEqual([]);
  });

  it("gives every gp-segmented tablist the liquid tab treatment", () => {
    /*
     * The header already crossfades a glass pill between views. A section
     * strip that stays a flat `gp-segmented` is the same control in a
     * different material, which is how every page looked unlike the chrome
     * above it. The class is discovered from the markup so a new tablist
     * cannot ship without the pill.
     */
    const tablists: { file: string; tag: string }[] = [];
    const missing: string[] = [];
    for (const file of svelteFiles(componentsDir)) {
      const source = readFileSync(file, "utf8");
      const rel = relative(componentsDir, file).split(sep).join("/");
      for (const match of source.matchAll(/<(?:div|nav)\b[^>]*\bgp-segmented\b[^>]*>/g)) {
        const tag = match[0];
        if (!/\brole="tablist"/.test(tag)) continue;
        tablists.push({ file: rel, tag });
        if (!/\bgp-liquid-tabs\b/.test(tag)) missing.push(rel);
      }
    }
    expect(tablists.length, "no gp-segmented tablist was found").toBeGreaterThanOrEqual(2);
    expect(missing).toEqual([]);
  });

  it("draws the status bar on the window's ground, as the two top rows are", () => {
    // Same cover the Resolve pane used: a near-opaque fill (or a promoted
    // compositor layer) makes the window material look like it "did not
    // work". The status bar is chrome, so it must not grow its own CSS
    // filter either — that is the float-tier rule above. It also paints no
    // band: `bg-surface` made it a darker strip across the foot of every page,
    // so macOS clears the fill in a rule of its own (not `gp-repo-tabs`, which
    // the harnesses and tests match as the top rows) and other platforms wear
    // `bg-background`.
    const source = readFileSync(
      new URL("../src/lib/components/StatusBar.svelte", import.meta.url),
      "utf8",
    );
    const footer = source.match(/<footer[\s\S]*?class="([^"]+)"/)?.[1];
    const tokens = footer?.split(/\s+/) ?? [];
    expect(tokens).toContain("gp-glass");
    expect(tokens).toContain("gp-status-bar");
    expect(tokens).toContain("bg-background");
    expect(tokens.some((token) => token.startsWith("bg-surface"))).toBe(false);
    expect(tokens).not.toContain("gp-gpu");
    expect(css).toMatch(/html\.macos \.gp-glass\.gp-status-bar \{\s*background-color: transparent;\s*\}/);
    expect(css).toMatch(/html\.macos \.gp-glass\.gp-status-bar \{\s*background-image: none;\s*box-shadow: none;\s*\}/);
  });

  it("floats the sidebar and workspace as rounded cards on a small gutter", () => {
    // Both panes take their margin and radius from the same two tokens, so
    // the gap between them matches the gap around them and the corners
    // agree. The gutter is what makes them float on the window's ground (with
    // none, each card's top edge met the chrome as a line), and it stays
    // small: a wide band of shell hue was reported as wasted space.
    const tokens = css.match(/html\.macos \{\s*--gp-pane-gutter:\s*(\d+)px;\s*--gp-pane-radius:\s*(\d+)px;/);
    expect(Number(tokens?.[1])).toBeGreaterThan(0);
    expect(Number(tokens?.[1])).toBeLessThanOrEqual(8);
    expect(Number(tokens?.[2])).toBeGreaterThan(0);
    const workspace = css.match(/html\.macos \.gp-workspace \{([^}]+)\}/)?.[1];
    expect(workspace).toMatch(/margin:\s*var\(--gp-pane-gutter\);/);
    expect(workspace).toMatch(/border-radius:\s*var\(--gp-pane-radius\);/);
    const sidebar = css.match(/html\.macos \.gp-sidebar \{([^}]+)\}/)?.[1];
    expect(sidebar).toMatch(/margin:\s*var\(--gp-pane-gutter\) 0 var\(--gp-pane-gutter\) var\(--gp-pane-gutter\);/);
    expect(sidebar).toMatch(/border-radius:\s*var\(--gp-pane-radius\);/);
    expect(sidebar).toMatch(/height:\s*auto;/);
  });

  it("draws the header rows on the window's own ground, with no fill, so the panes float under them", () => {
    // Retired: a denser surface fill (0.78) with a drop shadow under the band.
    // Over every page it read as a separator. The rows now paint nothing and
    // show the shell, whose veil is denser than the workspace plate, so tab
    // labels keep at least the page's own contrast.
    const rule = css.match(/html\.macos \.gp-glass\.gp-repo-tabs \{([^}]+)\}/)?.[1];
    expect(rule).toMatch(/background-color:\s*transparent/);
    const veil = (block: string) => Number(block.match(/--mac-shell-veil:\s*([\d.]+)/)?.[1]);
    const plate = (block: string) => Number(block.match(/--mac-plate-fill:\s*rgb\([^/]+\/\s*calc\(([\d.]+)/)?.[1]);
    const dark = css.slice(css.indexOf("--mac-shell-veil: 0.55") - 2000, css.indexOf("--mac-shell-veil: 0.55") + 2000);
    expect(veil(dark)).toBeGreaterThan(plate(dark));
    const reduced = css.slice(css.indexOf("@media (prefers-reduced-transparency: reduce)"));
    expect(reduced).toMatch(
      /html\.macos \.gp-glass\.gp-repo-tabs \{[^}]*background-color:\s*rgb\(var\(--c-bg\)\)/,
    );
    // No sheen, edge or shadow on either row: nothing marks where the chrome ends.
    const joined = [...css.matchAll(/html\.macos \.gp-glass\.gp-repo-tabs \{([^}]+)\}/g)].map((m) => m[1]);
    expect(joined.some((body) => /background-image:\s*none/.test(body) && /box-shadow:\s*none/.test(body))).toBe(true);
    expect(css).not.toMatch(/\.gp-repo-tabs \+ \.gp-glass\.gp-repo-tabs/);
  });

  it("gives both header rows that same fill, and the Reduce Transparency override keyed on the attribute", () => {
    // One selector serves both rows (the title bar with the tabs and the view
    // bar), so the reduced-transparency rules below cover both with no second
    // list.
    const app = readFileSync(new URL("../src/App.svelte", import.meta.url), "utf8");
    const viewBar = readFileSync(new URL("../src/lib/components/ViewBar.svelte", import.meta.url), "utf8");
    const header = app.slice(app.indexOf("<header"), app.indexOf("<header") + 400);
    expect(header).toMatch(/class="[^"]*\bgp-glass\b[^"]*\bgp-repo-tabs\b/);
    expect(viewBar).toMatch(/class="[^"]*\bgp-glass\b[^"]*\bgp-repo-tabs\b/);
    expect(viewBar).toMatch(/<nav[^>]*\bdata-viewbar\b/s);
    expect(css).toMatch(
      /html\.macos\[data-transparency="reduced"\] \.gp-glass\.gp-repo-tabs \{[^}]*background-color:\s*rgb\(var\(--c-bg\)\)/,
    );
    // Neither row paints its own backdrop filter: they are always-on chrome.
    for (const source of [header, viewBar]) {
      expect(source).not.toMatch(/backdrop-blur|backdrop-filter/);
    }
  });

  it("keeps the diffuse scroll edge free of any backdrop filter, and off at blur 0 and under Reduce Transparency", () => {
    // The strips once carried the one backdrop filter in chrome; over the
    // translucent title bar it drew a hard-edged lighter box at the strip
    // end. Blur is for floating chrome only, so the strips paint none.
    const from = css.indexOf("/* Header lane I: diffuse scroll edge */");
    const block = css.slice(from, css.indexOf(".gp-scroll-cue-btn[data-hover-only]", from));
    const strip = block.slice(block.indexOf(".gp-scroll-diffuse-strip {"), block.indexOf("}", block.indexOf(".gp-scroll-diffuse-strip {")));
    expect(strip).not.toMatch(/backdrop-filter/);
    expect(block).not.toMatch(/backdrop-filter/);
    expect(block).toMatch(/html\[data-float-blur="off"\][^{]*\{[^}]*display:\s*none/);
    expect(block).toMatch(/html\[data-transparency~="reduced"\][^{]*\{[^}]*display:\s*none/);
    // The media query sits at the end of app.css (contract tests that find the
    // first block of a query by prefix must not land on it), so it is read
    // from the whole sheet rather than from the block above.
    expect(css).toMatch(/@media[^{]*prefers-reduced-transparency: reduce[^{]*\{\s*\.gp-scroll-diffuse \{\s*display:\s*none/);
  });
});
