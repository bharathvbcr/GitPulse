// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { wallClockBudget } from "../src/lib/testing/wallClock";
import {
  DEFAULT_BASELINE_FILE,
  RULES,
  buildBaseline,
  classifyViolations,
  compareToBaseline,
  countViolations,
  fontShorthandSize,
  lintFiles,
  lintRepo,
  lintSource,
  main,
  readBaseline,
  readGateConfig,
  type Violation,
} from "./design-lint.mjs";

/**
 * Linting the whole committed tree is the one heavy thing these tests do, and
 * two of them do it: "passes the strict gate on this tree" and the baseline's
 * fresh run. Measured per test: about 1.3 s on an ordinary run, 1.8-3.3 s on
 * the CI runners, 5.3 s once under coverage on CI. On a Windows laptop
 * (i7-12700H, 2026-12-04) a warm run took 7.1-11.3 s over four runs, and an
 * earlier measurement of the first lint in a freshly created worktree took
 * 20.9 s; vitest's flat 5 s default failed the baseline test there 4 runs in 4.
 * Both tests share this budget, which covers that first read, scaled under
 * coverage like every other wall-clock limit (`wallClock.ts`).
 */
const WHOLE_TREE_LINT_MS = wallClockBudget(30_000);

const FIXTURES = fileURLToPath(new URL("./fixtures/design-lint/", import.meta.url));

function fixture(name: string): string {
  return readFileSync(path.join(FIXTURES, name), "utf8");
}

/** The fixture is linted under a path of the kind the rule scans. */
function hits(rule: number, name: string, as?: string): Violation[] {
  const target = as ?? (name.endsWith(".ts.txt") ? "src/lib/fixture.ts" : name.endsWith(".css") ? "src/app.css" : `src/lib/${name}`);
  return lintSource(target, fixture(name)).filter((v) => v.rule === rule);
}

const pad = (n: number) => String(n).padStart(2, "0");

/** rule -> [positive count, svelte negative file exists] */
const SVELTE_RULES: Record<number, number> = { 1: 6, 2: 5, 3: 7, 4: 6, 5: 3, 6: 4, 7: 5, 8: 4, 9: 6, 10: 6, 11: 4, 12: 5, 13: 5, 14: 12, 16: 3, 19: 5, 21: 5, 22: 3, 23: 4 };

describe("design-lint rules: one positive and one negative fixture each", () => {
  for (const [rule, expected] of Object.entries(SVELTE_RULES)) {
    const id = Number(rule);
    it(`rule ${id} flags its positive fixture`, () => {
      const found = hits(id, `rule-${pad(id)}.positive.svelte`);
      expect(found.map((v) => `${v.line}:${v.message}`)).toHaveLength(expected);
    });
    it(`rule ${id} stays silent on its negative fixture`, () => {
      const found = hits(id, `rule-${pad(id)}.negative.svelte`);
      expect(found.map((v) => `${v.line}:${v.message}`)).toEqual([]);
    });
  }

  it("rule 15 flags an animated class missing from either reduced-motion list, and a list that disagrees with the other", () => {
    const found = hits(15, "rule-15.positive.css");
    const messages = found.map((v) => v.message).sort();
    expect(messages).toEqual(
      [
        ".gp-fancy animates but is not in the @media (prefers-reduced-motion: reduce) list",
        '.gp-fancy animates but is not in the html[data-motion="reduced"] list',
        ".unlisted animates but is not in the @media (prefers-reduced-motion: reduce) list",
        '.unlisted animates but is not in the html[data-motion="reduced"] list',
        ".only-media is in the prefers-reduced-motion list but not the data-motion list",
        ".only-attr is in the data-motion list but not the prefers-reduced-motion list",
      ].sort(),
    );
  });

  it("rule 15 accepts listed classes, gated no-preference rules, comments, keyframes and class*= patterns", () => {
    expect(hits(15, "rule-15.negative.css")).toEqual([]);
  });

  it("rule 15 reads only src/app.css", () => {
    expect(lintSource("src/other.css", fixture("rule-15.positive.css")).filter((v) => v.rule === 15)).toEqual([]);
  });

  it("rule 3 also scans TypeScript class strings, and ignores comments and plain words there", () => {
    expect(hits(3, "rule-03.positive.ts.txt").map((v) => v.message.split(":")[0])).toEqual(["text-rose-400", "bg-rose-500/20"]);
    expect(hits(3, "rule-03.negative.ts.txt")).toEqual([]);
  });

  it("rule 10 scans TypeScript for duration literals only, ignoring comments, tokens and strings", () => {
    expect(hits(10, "rule-10.positive.ts.txt")).toHaveLength(2);
    expect(hits(10, "rule-10.negative.ts.txt")).toEqual([]);
  });

  it("rule 10 leaves its owners alone", () => {
    expect(lintSource("src/lib/motion/tokens.ts", fixture("rule-10.positive.ts.txt")).filter((v) => v.rule === 10)).toEqual([]);
    expect(lintSource("src/lib/ui/transitions.ts", fixture("rule-10.positive.ts.txt")).filter((v) => v.rule === 10)).toEqual([]);
  });

  it("rule 9 flags arbitrary animations and layout transitions written as arbitrary values, and stays silent on the compositor ones", () => {
    const found = hits(9, "rule-09-arbitrary.positive.svelte");
    expect(found.map((v) => v.message.split(": ")[0])).toEqual([
      "animate-[gp-slide_200ms_ease-out]",
      "animate-[gp-slide_var(--gp-dur-base)_var(--gp-ease-out)]",
      "[animation:gp-slide_var(--gp-dur-base)]",
      "transition-[max-height_var(--gp-dur-base)]",
      "transition-[opacity,width]",
      "[transition:height_var(--gp-dur-base)]",
      "[transition-property:margin-inline-start,padding-inline]",
      "transition-[inline-size]",
    ]);
    expect(hits(9, "rule-09-arbitrary.negative.svelte")).toEqual([]);
  });

  it("rule 9 reads class strings in TypeScript too", () => {
    const ts = lintSource("src/lib/x.ts", 'export const c = "transition-[width] animate-[x_var(--gp-dur-base)] transition-[opacity]";\n').filter((v) => v.rule === 9);
    expect(ts.map((v) => v.message.split(": ")[0])).toEqual(["transition-[width]", "animate-[x_var(--gp-dur-base)]"]);
  });

  it("rule 10 flags a duration or easing literal inside an arbitrary animation or transition, and not a token", () => {
    const literal = lintSource("src/lib/x.svelte", '<div class="animate-[gp-slide_200ms_ease-out] [transition:opacity_0.2s] transition-[opacity_150ms_linear]"></div>\n').filter((v) => v.rule === 10);
    expect(literal).toHaveLength(3);
    const tokens = lintSource("src/lib/x.svelte", '<div class="animate-[gp-slide_var(--gp-dur-base)_var(--gp-ease-out)] [transition:opacity_var(--gp-dur-fast)_var(--gp-ease-out)]"></div>\n').filter((v) => v.rule === 10);
    expect(tokens).toEqual([]);
  });

  it("rule 3 reads the copy vocabulary like any other file: it holds no palette class", () => {
    const real = readFileSync(fileURLToPath(new URL("../src/lib/ui/copy/vocabulary.ts", import.meta.url)), "utf8");
    expect(lintSource("src/lib/ui/copy/vocabulary.ts", real).filter((v) => v.rule === 3)).toEqual([]);
    expect(lintSource("src/lib/ui/copy/vocabulary.ts", 'export const n = "border-red-500/60!";\n').filter((v) => v.rule === 3)).toHaveLength(1);
  });

  it("rule 3 flags text-white paired with solid semantic fills and hover/focus:text-white, while allowing dark swatches and bg-black overlays", () => {
    const semanticFills = [
      '<a class="bg-accent text-white">Skip</a>',
      '<span class="bg-danger text-white">3</span>',
      '<span class="bg-ok text-white">OK</span>',
      '<span class="bg-warn text-white">Warn</span>',
      '<span class="bg-info text-white">Info</span>',
      '<span class="bg-unknown text-white">Unknown</span>',
      '<span class="text-white {flag.tone === \'rose\' ? \'bg-danger\' : \'bg-warn\'}">!</span>',
    ];
    for (const sample of semanticFills) {
      const found = lintSource("src/lib/x.svelte", sample).filter((v) => v.rule === 3);
      expect(found, sample).toHaveLength(1);
      expect(found[0].message).toContain("text-white");
    }

    const interactive = lintSource(
      "src/lib/x.svelte",
      '<button class="text-xs underline hover:text-white focus:text-white">Retry</button>',
    ).filter((v) => v.rule === 3);
    expect(interactive.map((v) => v.message.split(": ")[0])).toEqual(["hover:text-white", "focus:text-white"]);

    const allowed = [
      '<span class="inline-flex h-5 w-5 rounded-full text-micro font-semibold text-white ring-1 ring-background">AB</span>',
      '<span class="rounded-sm bg-black/60 px-1 text-micro text-white">Video</span>',
      '<span class="bg-warn/15 text-white">translucent tint</span>',
      '<span class="bg-danger text-onDanger">3</span>',
      '<button class="text-xs underline hover:text-textPrimary focus:text-textPrimary">Retry</button>',
    ];
    for (const sample of allowed) {
      expect(lintSource("src/lib/x.svelte", sample).filter((v) => v.rule === 3), sample).toEqual([]);
    }
  });

  it("TypeScript files run no rule but 1, 3, 9, 10 and 14 (strings only)", () => {
    const ts = lintSource("src/lib/x.ts", 'export const c = "text-[10px] border-t z-50 rounded-3xl text-amber-400 uppercase tracking-wide";\n');
    expect([...new Set(ts.map((v) => v.rule))]).toEqual([1, 3]);
  });

  it("rule 21 distinguishes icon/symbol-only buttons from labelled, dynamic, snippet, and spread buttons", () => {
    const r21 = (src: string) => lintSource("src/lib/x.svelte", src).filter((v) => v.rule === 21);
    expect(r21('<button type="button" title="Refresh"><RefreshCw size={14} /></button>')).toHaveLength(1);
    expect(r21('<button type="button">−</button>')).toHaveLength(1);
    expect(r21('<button type="button" aria-label="Refresh"><RefreshCw size={14} /></button>')).toEqual([]);
    expect(r21('<button type="button" aria-labelledby="lbl"><RefreshCw size={14} /></button>')).toEqual([]);
    expect(r21('<button type="button">{@render icon()}</button>')).toEqual([]);
    expect(r21('<button type="button" {...btnProps}><RefreshCw size={14} /></button>')).toEqual([]);
  });

  it("rule 22 requires both tabindex and onkeydown on clickable <tr> without inner interactive controls", () => {
    const r22 = (src: string) => lintSource("src/lib/x.svelte", src).filter((v) => v.rule === 22);
    expect(r22('<table><tbody><tr onclick={open}><td>file.ts</td></tr></tbody></table>')).toHaveLength(1);
    expect(r22('<table><tbody><tr tabindex="0" onclick={open}><td>file.ts</td></tr></tbody></table>')).toHaveLength(1);
    expect(r22('<table><tbody><tr onkeydown={onKey} onclick={open}><td>file.ts</td></tr></tbody></table>')).toHaveLength(1);
    expect(r22('<table><tbody><tr tabindex="0" onclick={open} onkeydown={onKey}><td>file.ts</td></tr></tbody></table>')).toEqual([]);
    expect(r22('<table><tbody><tr onclick={open}><td><button type="button">Open</button></td></tr></tbody></table>')).toEqual([]);
  });

  it("rule 23 flags silent danger notices and error-conditional blocks while allowing role, aria-live, and ancestor live regions", () => {
    const r23 = (src: string) => lintSource("src/lib/x.svelte", src).filter((v) => v.rule === 23);
    expect(r23('<div class="gp-notice" data-tone="danger">Failed</div>')).toHaveLength(1);
    expect(r23('{#if err}<p class="text-danger">{err}</p>{/if}')).toHaveLength(1);
    expect(r23('<div class="gp-notice" data-tone="danger" role="alert">Failed</div>')).toEqual([]);
    expect(r23('<div class="gp-notice" data-tone="danger" role={err ? "alert" : "status"}>{msg}</div>')).toEqual([]);
    expect(r23('{#if err}<p class="text-danger" aria-live="off">{err}</p>{/if}')).toEqual([]);
    expect(r23('<div role="alert">{#if err}<p class="text-danger">{err}</p>{/if}</div>')).toEqual([]);
  });
});

describe("design-lint widened scopes: <style> blocks, stylesheets and .ts strings", () => {
  const messages = (rule: number, name: string, as?: string) => hits(rule, name, as).map((v) => v.message.split(": ")[0]);

  it("rule 1 reads a literal font-size (px, rem, em, %, keyword) and @apply text-[Npx] in a <style> block, and not a token, inherit, calc() or a comment", () => {
    expect(messages(1, "rule-01-style.positive.svelte")).toEqual(["font-size", "font-size", "font-size", "font-size", "font-size", "font-size", "font", "font", "text-[10px]"]);
    expect(hits(1, "rule-01-style.negative.svelte")).toEqual([]);
  });

  it("rule 1 reads the size inside a font: shorthand, whatever precedes it and with or without spaces around the slash", () => {
    expect(fontShorthandSize("0.6875rem/1.8 var(--font-ui)")).toBe("0.6875rem");
    expect(fontShorthandSize("600 0.6875rem / 1.8 var(--font-ui)")).toBe("0.6875rem");
    expect(fontShorthandSize('italic small-caps 700 12px "Large Font", serif')).toBe("12px");
    expect(fontShorthandSize("0.75rem ui-monospace,SFMono-Regular,Menlo,monospace")).toBe("0.75rem");
    expect(fontShorthandSize("90% system-ui !important")).toBe("90%");
    expect(fontShorthandSize("large serif")).toBe("large");
  });

  it("rule 1 lets a font: shorthand name a token, a literal fallback inside it, a literal line-height, a system font or a keyword", () => {
    // The fallback is unreachable (the token contract test keeps every --text-* step defined) and
    // keeps an isolated page legible, so a literal inside var(--text-*, …) is allowed.
    expect(fontShorthandSize("600 var(--text-meta)/1.8 var(--font-ui)")).toBeNull();
    expect(fontShorthandSize("var(--text-xs, 0.75rem)/1.5 system-ui")).toBeNull();
    expect(fontShorthandSize("500 var(--text-sm, 0.8125rem) / 1.4 var(--font-ui)")).toBeNull();
    expect(fontShorthandSize("var(--text-xs)/1.8rem system-ui")).toBeNull();
    expect(fontShorthandSize("500 var(--fs)/1.8rem system-ui")).toBeNull();
    expect(fontShorthandSize("menu")).toBeNull();
    expect(fontShorthandSize("inherit")).toBeNull();
    expect(fontShorthandSize("normal 400 calc(var(--text-xs) * 1.1) serif")).toBeNull();
  });

  it("rule 1 reads a stylesheet, and exempts the token definitions in @theme and :root", () => {
    expect(messages(1, "rule-01.positive.css")).toEqual(["font-size", "text-[10px]", "font-size", "font-size", "font-size", "font-size", "font"]);
    expect(hits(1, "rule-01.negative.css")).toEqual([]);
  });

  it("rule 1 reads class strings in TypeScript, and not a comment, a token or an identifier", () => {
    expect(messages(1, "rule-01.positive.ts.txt")).toEqual(["text-[10px]", "text-[17px]"]);
    expect(hits(1, "rule-01.negative.ts.txt")).toEqual([]);
  });

  it("rule 3 reads @apply in <style> and in a stylesheet, dark: pairs included", () => {
    expect(messages(3, "rule-03-apply.positive.svelte")).toEqual(["border-rose-500/35", "bg-rose-500/10", "text-rose-400", "dark:text-amber-300"]);
    expect(hits(3, "rule-03-apply.negative.svelte")).toEqual([]);
    expect(messages(3, "rule-03.positive.css")).toEqual(["border-amber-500/30", "bg-amber-500/[0.05]", "dark:border-amber-400/60"]);
    expect(hits(3, "rule-03.negative.css")).toEqual([]);
  });

  it("rule 4 reads the declaration values of a stylesheet, and exempts custom properties and masks", () => {
    expect(hits(4, "rule-04.positive.css")).toHaveLength(3);
    expect(hits(4, "rule-04.negative.css")).toEqual([]);
  });

  it("rule 8 reads @apply opacity and border declarations in a stylesheet", () => {
    expect(messages(8, "rule-08.positive.css")).toEqual(["border-border/70", "border"]);
    expect(hits(8, "rule-08.negative.css")).toEqual([]);
  });

  it("rule 9 reads layout transitions in a stylesheet, and has no exception: the old gp-slide-docked utility is a hit", () => {
    expect(hits(9, "rule-09.positive.css")).toHaveLength(5);
    expect(hits(9, "rule-09.negative.css")).toEqual([]);
  });

  it("rule 10 reads duration and easing literals in a stylesheet, and not the token definitions or var() fallbacks", () => {
    expect(hits(10, "rule-10.positive.css")).toHaveLength(5);
    expect(hits(10, "rule-10.negative.css")).toEqual([]);
  });

  it("a stylesheet other than app.css is linted too, and rule 15 still reads app.css alone", () => {
    const css = ".x { font-size: 12px; animation: a 1s linear; }\n";
    expect(lintSource("src/status.css", css).map((v) => v.rule)).toEqual([1, 10]);
    expect(lintSource("src/app.css", css).map((v) => v.rule)).toContain(15);
    expect(lintSource("src/status.css", css).map((v) => v.rule)).not.toContain(15);
  });

  it("rule 14 reads the copy strings of a .ts file: two words, or one word under a display key", () => {
    const found = hits(14, "rule-14.positive.ts.txt");
    expect(found.map((v) => v.term)).toEqual(["MANVI", "harness", "code graph", "devmap", "attempt", "could not", "Retry", "Reload"]);
    expect(hits(14, "rule-14.negative.ts.txt")).toEqual([]);
  });

  it("rule 14 leaves the ban list itself and fixture data alone", () => {
    const text = 'export const t = "MANVI policy checks are failing";\n';
    expect(lintSource("src/lib/ui/copy/vocabulary.ts", text).filter((v) => v.rule === 14)).toEqual([]);
    expect(lintSource("src/lib/x.fixtures.ts", text).filter((v) => v.rule === 14)).toEqual([]);
    expect(lintSource("src/lib/x.ts", text).filter((v) => v.rule === 14)).toHaveLength(1);
  });

  it("rule 14 keeps a snake_case word that is prose in a .ts string, and drops one in an Error message, a path or a log pair", () => {
    const rule14 = (text: string) => lintSource("src/lib/x.ts", `export const t = ${text};\n`).filter((v) => v.rule === 14).map((v) => v.term);
    expect(rule14('"Match repository and run_id."')).toEqual(["snake_case identifier"]);
    expect(rule14('new Error("health: audit_coverage was corrupt")')).toEqual([]);
    expect(rule14('"go install x/go_orchestrator/cmd"')).toEqual([]);
    expect(rule14('"reached max_gap_ms=5"')).toEqual([]);
    expect(rule14('"skips node_modules itself"')).toEqual([]);
  });

  it("rule 14 reads a Markdown heading as copy and a #id or #hex as code", () => {
    const rule14 = (text: string) => lintSource("src/lib/x.ts", `export const t = ${text};\n`).filter((v) => v.rule === 14).map((v) => v.term);
    expect(rule14("\"## MANVI analysis\"")).toEqual(["MANVI"]);
    expect(rule14("\"#add harness\"")).toEqual([]);
    expect(rule14("\"#123 attempt\"")).toEqual([]);
  });

  it("rule 14 flags a retired verb at the start of a label, and only there", () => {
    const found = hits(14, "rule-14-verbs.positive.svelte");
    // Lines 1-3 of every fixture are its SPDX header; markup starts on line 4.
    expect(found.map((v) => `${v.line}:${v.term}`)).toEqual(["4:Retry", "5:Reload", "5:Reload", "6:Recheck", "7:Launch", "8:Retry", "9:Organise", "10:Retry", "10:Retry"]);
    expect(found[0].message).toContain('say "Try again"');
    expect(hits(14, "rule-14-verbs.negative.svelte")).toEqual([]);
  });

  it("rule 14 positions a retired verb on the verb, not on the whitespace before it", () => {
    const [hit] = lintSource("src/lib/x.svelte", "<button>\n    Retry\n</button>\n").filter((v) => v.rule === 14);
    expect({ line: hit.line, col: hit.col }).toEqual({ line: 2, col: 5 });
  });

  it("rule 17 flags a gp-* class in markup that no stylesheet defines, reporting it at the use", () => {
    const { violations } = lintFiles([
      ["src/app.css", fixture("rule-17.styles.css")],
      ["src/lib/x.svelte", fixture("rule-17.positive.svelte")],
    ]);
    const undefinedUses = violations.filter((v) => v.rule === 17);
    // Both fixtures open with a three-line SPDX header.
    expect(undefinedUses.map((v) => `${v.file}:${v.line}:${v.term}`)).toEqual([
      "src/lib/x.svelte:4:gp-missing",
      "src/lib/x.svelte:5:gp-input",
      "src/lib/x.svelte:5:gp-ghosty",
      "src/lib/x.svelte:8:gp-nope",
    ]);
  });

  it("rule 17 counts a class defined as a context, in a <style>, or in an @apply, and skips a dynamic prefix", () => {
    const { violations } = lintFiles([
      ["src/app.css", fixture("rule-17.negative.css")],
      ["src/lib/x.svelte", fixture("rule-17.negative.svelte")],
    ]);
    expect(violations.filter((v) => v.rule === 17)).toEqual([]);
  });

  it("rule 18 flags a defined gp-* class nothing uses, at its definition, and not one named only in :not()", () => {
    const { violations } = lintFiles([
      ["src/app.css", fixture("rule-17.styles.css")],
      ["src/lib/x.svelte", fixture("rule-17.positive.svelte")],
    ]);
    expect(violations.filter((v) => v.rule === 18).map((v) => `${v.file}:${v.line}:${v.term}`)).toEqual([
      "src/app.css:10:gp-menu-item",
      "src/app.css:13:gp-row",
      "src/app.css:16:gp-dead",
    ]);
  });

  it("rule 18 keeps a class alive that a script toggles, a dynamic prefix covers, @apply composes or index.html uses", () => {
    const entries: [string, string][] = [
      ["src/app.css", fixture("rule-17.negative.css")],
      ["src/lib/x.svelte", fixture("rule-17.negative.svelte")],
    ];
    expect(lintFiles(entries, RULES, '<div class="gp-boot-only"></div>').violations.filter((v) => v.rule === 18)).toEqual([]);
    expect(lintFiles(entries).violations.filter((v) => v.rule === 18).map((v) => v.term)).toEqual(["gp-boot-only"]);
  });

  it("a comment, a test file and a <style> body are not uses", () => {
    const css = "@utility gp-a { @apply p-1; }\n@utility gp-b { @apply p-1; }\n";
    const svelte = '<!-- gp-a -->\n<p class="x">a</p>\n<style>\n  .gp-b { color: red; }\n</style>\n';
    const { violations } = lintFiles([["src/app.css", css], ["src/lib/x.svelte", svelte]]);
    expect(violations.filter((v) => v.rule === 18).map((v) => v.term)).toEqual(["gp-a", "gp-b"]);
  });
});

describe("design-lint precision: the tricky negatives, one by one", () => {
  const svelte = (markup: string, rule: number) => lintSource("src/lib/x.svelte", markup).filter((v) => v.rule === rule);

  it("a spread is code, never an ellipsis in text", () => {
    expect(svelte("<script>\n  const a = [...items];\n  f(...args);\n  const o = { ...x };\n</script>\n<div {...rest}></div>\n", 13)).toEqual([]);
  });

  it("an ASCII ellipsis in a string is a hit and the real character is not", () => {
    expect(svelte('<p>{busy ? "Saving..." : "Saved"}</p>', 13)).toHaveLength(1);
    expect(svelte('<p>{busy ? "Saving…" : "Saved"}</p>', 13)).toEqual([]);
  });

  it("hex in an HTML, JS or CSS comment is not a hit", () => {
    expect(svelte("<!-- #ff0000 -->\n<script>\n  // #ff0000\n  /* #00ff00 */\n</script>\n<style>\n  /* #0000ff */\n</style>\n", 4)).toEqual([]);
  });

  it("text-[var(--x)] and other non-px arbitrary values are not type-scale hits", () => {
    expect(svelte('<p class="text-[var(--x)] text-[length:var(--y)] text-[2rem] text-[color:var(--z)]"></p>', 1)).toEqual([]);
  });

  it("allow-listed border utilities exempt rule 7, a variant-prefixed hairline does not", () => {
    for (const cls of ["gp-menu-sep", "gp-separator", "gp-card", "gp-field", "gp-field-multi", "gp-btn", "gp-chip", "gp-floor", "gp-select"]) {
      expect(svelte(`<div class="${cls} border-t"></div>`, 7)).toEqual([]);
    }
    expect(svelte('<div class="md:border-t"></div>', 7)).toHaveLength(1);
  });

  it("a side border that can only ever be transparent is spacing, not a rule 7 hairline", () => {
    expect(svelte('<div class="border-y border-transparent bg-clip-padding"></div>', 7)).toEqual([]);
    expect(svelte('<div class="row {m ? \'a\' : \'b\'} border-y border-transparent"></div>', 7)).toEqual([]);
    // Any colour that can paint keeps it a hairline: a plain one, a variant, a ternary branch.
    expect(svelte('<div class="border-y border-transparent border-accent"></div>', 7)).toHaveLength(1);
    expect(svelte('<div class="border-y border-transparent hover:border-border"></div>', 7)).toHaveLength(1);
    expect(svelte('<div class="border-y border-transparent {on ? \'border-accent\' : \'\'}"></div>', 7)).toHaveLength(1);
    // No colour at all is the default border colour, which paints.
    expect(svelte('<div class="border-y"></div>', 7)).toHaveLength(1);
  });

  it("transition-colors is allowed while transition-all is not", () => {
    expect(svelte('<a class="transition-colors"></a>', 9)).toEqual([]);
    expect(svelte('<a class="transition-all"></a>', 9)).toHaveLength(1);
  });

  it("variants, the important marker and an opacity suffix are peeled before matching", () => {
    expect(svelte('<a class="md:hover:!text-[10px] dark:bg-rose-500/20"></a>', 1)).toHaveLength(1);
    expect(svelte('<a class="md:hover:!text-[10px] dark:bg-rose-500/20"></a>', 3)).toHaveLength(1);
  });

  it("a block close tag is not read as the start of a regex literal", () => {
    const src = '{#if a}<b>x</b>{/if}<div class="text-[10px]">y</div>\n<p class="text-[11px]">z</p>';
    expect(svelte(src, 1)).toHaveLength(2);
  });

  it("a regex literal holding a quote does not swallow the rest of the script", () => {
    const src = '<script>\n  const re = /"[^"]*"/g;\n  const c = "text-[10px]";\n</script>\n';
    expect(svelte(src, 1)).toHaveLength(1);
  });

  it("class directives and *Class props are class sources", () => {
    expect(svelte('<Card iconClass="text-[10px]" class:text-[9px]={x} />', 1)).toHaveLength(2);
  });

  it("scoped styles: .gp-* owners, :not() contents and keyframes are not widget dialects", () => {
    expect(svelte("<style>\n  :global(.gp-seg-btn) { a: b }\n  .x:not(.chip) { a: b }\n  @keyframes link { from { a: b } }\n</style>", 12)).toEqual([]);
    expect(svelte("<style>\n  .chip { a: b }\n</style>", 12)).toHaveLength(1);
  });

  it("a textarea wearing the one-line pill gp-field is a widget dialect; gp-field-multi is the rounded rect", () => {
    expect(svelte('<textarea class="gp-field w-full"></textarea>', 12)).toHaveLength(1);
    expect(svelte('<textarea class={busy ? "gp-field opacity-50" : "gp-field"}></textarea>', 12)).toHaveLength(1);
    expect(svelte('<textarea class="gp-field gp-field-multi"></textarea><textarea class="gp-field-multi"></textarea>', 12)).toEqual([]);
    expect(svelte('<input class="gp-field" /><select class="gp-select"></select>', 12)).toEqual([]);
  });

  it("a literal border-radius length in <style> or a stylesheet is a radius picked by eye; tokens, 0 and circles are not", () => {
    expect(svelte("<style>\n  .a { border-radius: 9px; }\n  .b { border-top-left-radius: 0.5rem; }\n</style>", 5)).toHaveLength(2);
    expect(svelte("<style>\n  .a { border-radius: var(--gp-r-md); }\n  .b { border-radius: 50%; }\n  .c { border-radius: 0; }\n  .d { border-radius: calc(var(--gp-r-xs) / 2); }\n  .e { border-radius: var(--gp-r-full, 999px); }\n  .f { border-radius: 0 var(--gp-r-pane) var(--gp-r-pane) 0; }\n</style>", 5)).toEqual([]);
    const { violations } = lintFiles([["src/app.css", ".x {\n  border-radius: 28px;\n}\n"]]);
    expect(violations.filter((v) => v.rule === 5)).toHaveLength(1);
  });

  it("a select wears gp-select and a checkbox is the shared Checkbox", () => {
    expect(svelte('<select class="rounded border px-2"><option>a</option></select>', 12)).toHaveLength(1);
    expect(svelte("<select><option>a</option></select>", 12)).toHaveLength(1);
    expect(svelte('<label><input type="checkbox" bind:checked={x} /> draft</label>', 12)).toHaveLength(1);
    expect(svelte('<input type="checkbox" class="gp-check" checked={x} onchange={(e) => (x = e.currentTarget.checked)} />', 12)).toHaveLength(1);
    expect(svelte('<select class="gp-select" data-size="sm"><option>a</option></select><input type="text" class="gp-field" /><Checkbox ariaLabel="Draft" checked={x} />', 12)).toEqual([]);
    expect(lintSource("src/lib/components/Checkbox.svelte", '<input type="checkbox" class="gp-check" />').filter((v) => v.rule === 12)).toEqual([]);
  });

  it("a scoped rule that reshapes a primitive in this file's markup is a finding; colour and non-primitives are not", () => {
    // The shape that squared the code map's "Fit view": a descendant rule reaching a gp-btn.
    expect(svelte('<div class="zoom"><button class="gp-btn">Fit</button></div>\n<style>\n  .zoom button { height: 28px; border-radius: 5px; }\n</style>', 12)).toHaveLength(1);
    // Naming the primitive outright is the same override.
    expect(svelte('<div class="zoom"><button class="gp-btn">Fit</button></div>\n<style>\n  .zoom .gp-btn { padding: 0 10px; }\n</style>', 12)).toHaveLength(1);
    // A class the primitive also wears, on a field.
    expect(svelte('<input class="gp-field draft" />\n<style>\n  .draft { padding: 4px; }\n</style>', 12)).toHaveLength(1);
    // A multi-line field's height is the caller's (rows, a min-height); its shape is not.
    expect(svelte('<textarea class="gp-field-multi"></textarea>\n<style>\n  textarea { min-height: 78px; }\n</style>', 12)).toEqual([]);
    expect(svelte('<textarea class="gp-field-multi"></textarea>\n<style>\n  textarea { min-height: 78px; padding: 10px; }\n</style>', 12)).toHaveLength(1);
    // The rule's ancestor is elsewhere: the gp-btn is not inside .list, so nothing is reshaped.
    expect(svelte('<ul class="list"><li><button>Row</button></li></ul><button class="gp-btn">Go</button>\n<style>\n  .list button { padding: 8px; }\n</style>', 12)).toEqual([]);
    // Colour for a pressed state is the caller's; :global and :not(.gp-*) are not overrides.
    expect(svelte('<button class="gp-btn" aria-pressed="true">A</button>\n<style>\n  button[aria-pressed="true"] { background: red; border-color: red; }\n  :global(.x) button { padding: 0; }\n  :where(input):not(.gp-field) { padding: 8px; }\n</style>\n<input class="gp-field" />', 12)).toEqual([]);
  });

  it("hex needs a color position outside CSS: a whole quoted value or a [#hex] arbitrary value", () => {
    expect(svelte('<p title="Fixes #1234">x</p><button data-go={"#panel"}>y</button>', 4)).toEqual([]);
    expect(svelte("<p class=\"bg-[#abc]/50\"></p><i style={`color: ${c}`}></i>{x ? '#fff' : '#000'}", 4)).toHaveLength(3);
  });
});

describe("design-lint registry", () => {
  it("has one entry per rule 1-24, rule 14 being the single banned-terms entry", () => {
    expect(RULES.map((r) => r.id)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24]);
    for (const r of RULES) expect(Boolean(r.run) !== Boolean(r.runRepo), `rule ${r.id} has exactly one of run and runRepo`).toBe(true);
    expect(new Set(RULES.map((r) => r.name)).size).toBe(RULES.length);
    for (const r of RULES) expect(r.summary).not.toBe("");
    expect(RULES.filter((r) => r.id === 14).map((r) => r.name)).toEqual(["banned-ui-terms"]);
  });
});

describe("design-lint rule 19: page width cap", () => {
  const rule19 = (src: string, file = "src/lib/components/NewPanel.svelte") => lintSource(file, src).filter((v) => v.rule === 19);

  it("catches a cap added to a page that renders PageHeader", () => {
    const found = rule19('<PageHeader title="New" />\n<div class="gp-notice max-w-2xl">x</div>');
    expect(found).toHaveLength(1);
    expect(found[0].message).toContain("max-w-2xl");
    expect(found[0].line).toBe(2);
  });

  it("catches a cap on a page that wears gp-page or PageBody, in a file the lint was never told about", () => {
    expect(rule19('<PageBody><section class="gp-card max-w-4xl">x</section></PageBody>')).toHaveLength(1);
    expect(rule19('<div class="gp-page"><div class="max-w-[32rem]">x</div></div>')).toHaveLength(1);
  });

  it("still reads a migrated page that went back to a bare div", () => {
    const named = "src/lib/components/StoragePanel.svelte";
    expect(rule19('<div class="p-4"><div class="max-w-4xl">x</div></div>', named)).toHaveLength(1);
  });

  it("leaves a component that is not a page alone", () => {
    expect(rule19('<div class="max-w-md">a tooltip or a dialog</div>', "src/lib/components/Tooltip.svelte")).toEqual([]);
  });

  it("accepts the opt-out only with a reason, on the same element", () => {
    const page = (attr: string) => `<PageHeader title="x" />\n<select class="max-w-40" ${attr}></select>`;
    expect(rule19(page('data-width-cap="one select"'))).toEqual([]);
    expect(rule19(page('data-width-cap=""'))).toHaveLength(1);
    expect(rule19(`${page('data-width-cap="one select"')}\n<p class="max-w-xl">other element</p>`)).toHaveLength(1);
  });

  it("does not treat a share of the parent, full or none as a cap", () => {
    expect(rule19('<PageHeader title="x" /><span class="max-w-full max-w-[40%] max-w-none max-w-[var(--w)]"></span>')).toEqual([]);
  });
});

describe("design-lint rule 20: undefined semantic color tokens", () => {
  const APP_CSS = [
    "@theme {",
    "  --color-background: rgb(var(--c-bg));",
    "  --color-surface: rgb(var(--c-surface));",
    "  --color-surfaceHover: rgb(var(--c-surface-hover));",
    "  --color-border: rgb(var(--c-border));",
    "  --color-accent: rgb(var(--c-accent));",
    "  --color-textPrimary: rgb(var(--c-text));",
    "  --color-textMuted: rgb(var(--c-text-muted));",
    "  --color-ok: rgb(var(--c-ok));",
    "  --color-warn: rgb(var(--c-warn));",
    "  --color-danger: rgb(var(--c-danger));",
    "  --color-edgeSoft: var(--gp-edge-soft);",
    "}",
  ].join("\n");

  const rule20 = (entries: [string, string][]) =>
    lintFiles([["src/app.css", APP_CSS], ...entries]).violations.filter((v) => v.rule === 20);

  it("flags text-text, text-warning, text-success, and border-edge-soft in Svelte markup", () => {
    const found = rule20([
      [
        "src/lib/components/Sample.svelte",
        [
          '<div class="border border-edge-soft bg-surface">',
          '  <span class="text-text">Primary</span>',
          '  <span class="text-warning">Warning</span>',
          '  <span class="text-success">Success</span>',
          "</div>",
        ].join("\n"),
      ],
    ]);
    expect(found.map((v) => `${v.line}:${v.term}`)).toEqual([
      "1:border-edge-soft",
      "2:text-text",
      "3:text-warning",
      "4:text-success",
    ]);
  });

  it("flags undeclared semantic color utilities with variants, opacity, side prefixes, and in .ts and .css @apply", () => {
    const found = rule20([
      [
        "src/lib/components/Variants.svelte",
        '<div class="hover:text-warning/80 border-t-edge-soft bg-surfaceSecondary text-textSecondary"></div>\n',
      ],
      ["src/lib/tone.ts", 'export const badge = "text-warning bg-ok/15 text-success";\n'],
      ["src/extra.css", ".banner { @apply text-text border-edge-soft; }\n"],
    ]);
    expect(found.map((v) => `${v.file}:${v.term}`)).toEqual([
      "src/extra.css:text-text",
      "src/extra.css:border-edge-soft",
      "src/lib/components/Variants.svelte:text-warning",
      "src/lib/components/Variants.svelte:border-t-edge-soft",
      "src/lib/components/Variants.svelte:bg-surfaceSecondary",
      "src/lib/components/Variants.svelte:text-textSecondary",
      "src/lib/tone.ts:text-warning",
      "src/lib/tone.ts:text-success",
    ]);
  });

  it("passes canonical @theme tokens, built-in color keywords, and built-in non-color utilities", () => {
    const found = rule20([
      [
        "src/lib/components/Clean.svelte",
        [
          '<div class="bg-background hover:bg-surfaceHover border border-edgeSoft border-0 border-2 border-t">',
          '  <p class="text-xs text-sm text-meta text-micro text-display text-left text-center text-wrap text-ellipsis text-textPrimary text-textMuted">',
          '    <span class="text-ok bg-warn/15 text-danger border-accent/65">ok</span>',
          '    <span class="bg-transparent text-current bg-white/10 bg-black/10 text-[var(--c-text)] bg-size-[16px_16px] outline-solid fill-none stroke-2">ok</span>',
          "  </p>",
          "</div>",
        ].join("\n"),
      ],
      ["src/lib/clean.ts", 'export const cls = "bg-ok/15 text-textPrimary border-edgeSoft";\n'],
    ]);
    expect(found).toEqual([]);
  });

  it("does not flag classes defined in a component <style> block or non-class SVG/CSS strings in .ts", () => {
    const found = rule20([
      [
        "src/lib/components/LocalStyle.svelte",
        '<div class="bg-ok-tint">ok</div>\n<style>\n  .bg-ok-tint { background: rgb(var(--c-ok) / 0.1); }\n</style>\n',
      ],
      [
        "src/lib/svg.ts",
        [
          'export const svg = `<path stroke-width="2" fill-opacity="0.2" text-anchor="middle" />`;',
          'export const note = { id: "accent-adjusted", box: "border-box" };',
        ].join("\n"),
      ],
    ]);
    expect(found).toEqual([]);
  });
});

describe("design-lint rule 14: banned UI terms", () => {
  const rule14 = (src: string, file = "src/lib/x.svelte") => lintSource(file, src).filter((v) => v.rule === 14);

  it("reads exactly the vocabulary's BANNED_UI_TERMS, and nothing from the retired-verb or voice lists", () => {
    const found = rule14("<p>It will reload and you must click Click here! Fetch it successfully</p>");
    expect(found.map((v) => v.message)).toEqual([expect.stringContaining("successfully")]);
    // RETIRED_VERB_TERMS / VOICE_TERMS words ("reload", "!") are not rule 14.
    expect(rule14("<p>Reload now!</p>")).toEqual([]);
  });

  it("accepts \"project\" qualified as the vendor's own term, and still fails a bare \"project\" that means repository", () => {
    for (const ok of ["Firebase project", "Google Cloud project", "GCP project", "the project alias", "project aliases", "the project ID", "project IDs"]) {
      expect(rule14(`<p>Use the ${ok} here</p>`), ok).toEqual([]);
    }
    for (const bad of ["Open the project", "Switch project", "This project has no commits", "project identity", "Select a project…"]) {
      expect(rule14(`<p>${bad}</p>`), bad).toHaveLength(1);
    }
    expect(rule14('<span title="Open the project"></span>')).toHaveLength(1);
  });

  it("accepts \"repo\" as a URL path segment and still fails \"repo\" in prose", () => {
    expect(rule14('<input placeholder="https://github.com/owner/repo.git" />')).toEqual([]);
    expect(rule14('<input placeholder="git@github.com:owner/repo" />')).toEqual([]);
    expect(rule14("<p>Open this repo</p>")).toHaveLength(1);
    expect(rule14("<p>The repo.git file</p>")).toHaveLength(1);
  });

  it("accepts the search filter operator \"repo:\" and still fails \"repo\" in prose, a capitalized label or a colon elsewhere", () => {
    expect(rule14("<p>Narrow with repo: or label: to reach the rest</p>")).toEqual([]);
    expect(rule14("<p>Narrow with repo:gitpulse</p>")).toEqual([]);
    expect(rule14("<p>Repo: gitpulse</p>")).toHaveLength(1);
    expect(rule14("<p>Open this repo: it is large</p>")).toHaveLength(1);
    expect(rule14("<p>Open this repo now</p>")).toHaveLength(1);
    expect(rule14("<p>Pick a repo</p>")).toHaveLength(1);
  });

  it("records the term on a rule 14 hit, so an allow entry can excuse one word and not the rule", () => {
    const hits = rule14("<p>Open the project and the repo</p>");
    expect(hits.map((v) => v.term)).toEqual(["project", "repo"]);
    const verdict = classifyViolations(hits, { allow: [{ rule: 14, file: "src/lib/x.svelte", term: "project", reason: "vendor term" }], deferred: [] });
    expect(verdict.allowed.map((v) => v.term)).toEqual(["project"]);
    expect(verdict.open.map((v) => v.term)).toEqual(["repo"]);
    const stale = classifyViolations(hits, { allow: [{ rule: 14, file: "src/lib/x.svelte", term: "ticket", reason: "vendor term" }], deferred: [] });
    expect(stale.stale).toHaveLength(1);
  });

  it("names the hit, the listed term and the replacement, at the position of the match", () => {
    const [hit] = rule14("<p>\n  Last attempt</p>");
    expect(hit).toMatchObject({ rule: 14, line: 2, col: 8 });
    expect(hit.message).toBe('"attempt" (attempt): say "run"');
  });

  it("reports every occurrence in a text node, and each entry that matches the same words", () => {
    expect(rule14("<p>An attempt, then another attempt</p>")).toHaveLength(2);
    expect(rule14("<p>The repo map</p>").map((v) => v.message.match(/\(([^)]+)\)/)?.[1])).toEqual(["repo map", "repo"]);
  });

  it("is case sensitive where the vocabulary is (MANVI yes, Manvi no) and not where it is not", () => {
    expect(rule14("<p>MANVI policy</p>")).toHaveLength(1);
    expect(rule14("<p>Manvi policy</p>")).toEqual([]);
    expect(rule14("<p>Options</p><p>options</p>")).toHaveLength(1);
    expect(rule14("<p>ATTEMPT</p>")).toHaveLength(1);
  });

  it("does not see code: bare identifiers and property access, a script, an import path or a comment", () => {
    const src = [
      '<script lang="ts">',
      '  import { x } from "$lib/projects/attempt-store";',
      '  const label = "Retry attempt";',
      "</script>",
      "<!-- the attempt lane -->",
      "<p>{attempt} {run.attempt.lane} {project} {harness?.repo}</p>",
    ].join("\n");
    expect(rule14(src)).toEqual([]);
  });

  it("reads the string literals of a mustache in text or in a display attribute", () => {
    expect(rule14('<p>{cond ? "Retry attempt" : "Done"}</p>')).toHaveLength(1);
    expect(rule14('<p>{cond ? `an attempt on ${x}` : "none"}</p>')).toHaveLength(1);
    expect(rule14('<a title={x ? "Open repo" : "Close"}>y</a>')).toHaveLength(1);
    expect(rule14('<Panel heading={x || "No project"} />')).toHaveLength(1);
    expect(rule14('<a class={x ? "attempt" : ""} href={"/repo"} id={"lane"} data-testid={"attempt"}>y</a>')).toEqual([]);
  });

  it("skips the mustache strings that are code: comparisons, call arguments, block tags, handlers", () => {
    expect(rule14('<p>{kind === "attempt" ? "Done" : "Open"}</p>')).toEqual([]);
    expect(rule14('<p>{"attempt" == kind ? "Done" : "Open"} {kind !== "lane"}</p>')).toEqual([]);
    expect(rule14('<p>{invoke("devmap_status")} {f(a, "attempt")}</p>')).toEqual([]);
    expect(rule14('{#if kind === "lane"}<p>x</p>{:else if kind === "attempt"}<p>y</p>{/if}')).toEqual([]);
    expect(rule14('<Row onTools={() => open("devmap")} onclick={() => go("project")} />')).toEqual([]);
    // A grouping paren is not a call, and copy next to a comparison is still copy.
    expect(rule14('<p>{(busy ? "Retry attempt" : "Done")}</p>')).toHaveLength(1);
    expect(rule14('<p>{kind === "x" ? "Retry attempt" : "Done"}</p>')).toHaveLength(1);
  });

  it("does not read data-testid or other data-* hooks, on elements or components, but does read data-tip", () => {
    expect(rule14('<button data-testid="attempt-retry"></button><Row data-testid="project lane" data-x="harness" />')).toEqual([]);
    expect(rule14('<span data-tip="Open the project"></span>')).toHaveLength(1);
    expect(rule14('<span data-tooltip="Open the project"></span>')).toHaveLength(1);
  });

  it("reads the display attributes of an element and any prop of a component, not class, href or id", () => {
    expect(rule14('<a title="attempt" aria-label="lane" placeholder="project" alt="harness" label="MANVI"></a>')).toHaveLength(5);
    expect(rule14('<Panel heading="attempt" caption="lane"></Panel>')).toHaveLength(2);
    expect(rule14('<a class="attempt lane" href="/project/repo" id="harness"></a>')).toEqual([]);
  });

  it("reads the copy strings of a .ts file, and never a stylesheet", () => {
    expect(lintSource("src/lib/x.ts", 'export const t = "Open this attempt";\n').filter((v) => v.rule === 14)).toHaveLength(1);
    expect(lintSource("src/app.css", ".attempt { content: 'attempt'; }\n").filter((v) => v.rule === 14)).toEqual([]);
  });

  it("the linter and the vocabulary agree: every listed term is a hit in text, via the shared list", async () => {
    const { BANNED_UI_TERMS } = await import("../src/lib/ui/copy/vocabulary");
    const samples: Record<string, string> = {
      "code graph": "code graph", "repo map": "repo map", codeintel: "codeintel", devmap: "devmap", MANVI: "MANVI",
      harness: "harness", sidecar: "sidecar", posture: "posture", attempt: "attempt", lane: "lane",
      "linked checkout": "linked checkout", ticket: "ticket", repo: "repo", project: "project", Preferences: "Preferences",
      Options: "Options", "min rung": "min rung", rung: "rung", "ledger record": "ledger record", "generation N": "generation 12",
      is_fresh: "is_fresh", "snake_case identifier": "some_name", successfully: "successfully", Oops: "Oops",
      "could not": "The log could not be read",
    };
    for (const t of BANNED_UI_TERMS) {
      expect(samples[t.term], `a sample for ${t.term}`).toBeDefined();
      const messages = rule14(`<p>${samples[t.term]}</p>`).map((v) => v.message);
      expect(messages.some((m) => m.includes(`(${t.term})`)), t.term).toBe(true);
    }
  });
});

describe("design-lint ratchet", () => {
  const v = (rule: number, file: string, n: number): Violation[] =>
    Array.from({ length: n }, (_, i) => ({ rule, file, line: i + 1, col: 1, message: "m" }));

  it("builds a baseline with per-rule, per-file counts, totals and the commit", () => {
    const b = buildBaseline([...v(1, "src/a.svelte", 2), ...v(1, "src/b.svelte", 1), ...v(3, "src/a.svelte", 4)], "abc123");
    expect(b.commit).toBe("abc123");
    expect(b.rules["1"]).toMatchObject({ total: 3, files: { "src/a.svelte": 2, "src/b.svelte": 1 } });
    expect(b.rules["3"].total).toBe(4);
    expect(b.rules["2"]).toMatchObject({ total: 0, files: {} });
    expect(b.retake).toContain("BASE_SHA");
  });

  it("flags an increase, a new file with violations and a rule absent from the baseline", () => {
    const base = buildBaseline(v(1, "src/a.svelte", 2), "c");
    const cmp = compareToBaseline(countViolations([...v(1, "src/a.svelte", 3), ...v(1, "src/new.svelte", 1), ...v(5, "src/a.svelte", 1)]), base);
    expect(cmp.increases).toEqual([
      { rule: 1, file: "src/a.svelte", before: 2, after: 3, isNew: false },
      { rule: 1, file: "src/new.svelte", before: 0, after: 1, isNew: true },
      { rule: 5, file: "src/a.svelte", before: 0, after: 1, isNew: true },
    ]);
  });

  it("reports a decrease as progress and does not count it as an increase", () => {
    const base = buildBaseline([...v(1, "src/a.svelte", 5), ...v(2, "src/b.svelte", 1)], "c");
    const cmp = compareToBaseline(countViolations(v(1, "src/a.svelte", 2)), base);
    expect(cmp.increases).toEqual([]);
    expect(cmp.decreases).toEqual([
      { rule: 1, file: "src/a.svelte", before: 5, after: 2 },
      { rule: 2, file: "src/b.svelte", before: 1, after: 0 },
    ]);
  });

  it("holds when the counts are equal", () => {
    const base = buildBaseline(v(1, "src/a.svelte", 2), "c");
    expect(compareToBaseline(countViolations(v(1, "src/a.svelte", 2)), base)).toEqual({ increases: [], decreases: [] });
  });
});

describe("design-lint CLI against a scratch repository", () => {
  let dir = "";
  let logs: string[] = [];

  const git = (...args: string[]) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", ...args], { cwd: dir, encoding: "utf8" }).trim();
  const write = (rel: string, body: string) => {
    mkdirSync(path.dirname(path.join(dir, rel)), { recursive: true });
    writeFileSync(path.join(dir, rel), body);
  };
  const run = (...args: string[]) => {
    logs = [];
    const code = main(["--root", dir, ...args]);
    return { code, out: logs.join("\n") };
  };

  beforeEach(() => {
    dir = mkdtempSync(path.join(tmpdir(), "design-lint-"));
    logs = [];
    vi.spyOn(console, "log").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
    vi.spyOn(console, "error").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
    git("init", "-q");
    write("src/a.svelte", '<p class="text-[10px] text-[11px]">a</p>\n');
    git("add", "-A");
    git("commit", "-q", "-m", "seed");
  });

  afterEach(() => {
    vi.restoreAllMocks();
    rmSync(dir, { recursive: true, force: true });
  });

  it("cannot run without a baseline, and says so with exit 2 rather than passing", () => {
    const r = run();
    expect(r.code).toBe(2);
    expect(r.out).toContain("no baseline");
  });

  it("writes the baseline with the HEAD sha and then passes against it", () => {
    expect(run("--baseline").code).toBe(0);
    const written = JSON.parse(readFileSync(path.join(dir, "scripts", "design-lint.baseline.json"), "utf8"));
    expect(written.commit).toBe(git("rev-parse", "HEAD"));
    expect(written.rules["1"].files).toEqual({ "src/a.svelte": 2 });
    expect(run().code).toBe(0);
  });

  it("refuses to take a baseline over uncommitted changes under src/", () => {
    write("src/a.svelte", '<p class="text-[10px]">a</p>\n');
    const r = run("--baseline");
    expect(r.code).toBe(2);
    expect(r.out).toContain("uncommitted");
    expect(existsSync(path.join(dir, "scripts", "design-lint.baseline.json"))).toBe(false);
  });

  it("fails when a count rises, names the line, and passes again once it is fixed", () => {
    run("--baseline");
    write("src/a.svelte", '<p class="text-[10px] text-[11px]">a</p>\n<p class="text-[12px]">b</p>\n');
    const bad = run();
    expect(bad.code).toBe(1);
    expect(bad.out).toContain("rule 1  src/a.svelte: 2 -> 3");
    expect(bad.out).toContain("src/a.svelte:2:");
    write("src/a.svelte", '<p class="text-[10px] text-[11px]">a</p>\n');
    expect(run().code).toBe(0);
  });

  it("fails on a new file with a violation and passes on a new clean file", () => {
    run("--baseline");
    write("src/clean.svelte", '<p class="text-xs">ok</p>\n');
    expect(run().code).toBe(0);
    write("src/new.svelte", '<p class="z-50">x</p>\n');
    const bad = run();
    expect(bad.code).toBe(1);
    expect(bad.out).toContain("src/new.svelte: 0 -> 1 (new)");
  });

  it("prints a decrease as progress and still exits 0", () => {
    run("--baseline");
    write("src/a.svelte", '<p class="text-[10px]">a</p>\n');
    const r = run();
    expect(r.code).toBe(0);
    expect(r.out).toContain("progress: 1 violation fixed");
  });

  it("--json carries the verdict, totals and the violations over baseline", () => {
    run("--baseline");
    write("src/a.svelte", '<p class="text-[10px] text-[11px] text-[12px]">a</p>\n');
    const r = run("--json");
    const parsed = JSON.parse(r.out);
    expect(r.code).toBe(1);
    expect(parsed.ok).toBe(false);
    expect(parsed.totals["1"]).toBe(3);
    expect(parsed.baselineTotals["1"]).toBe(2);
    expect(parsed.increases).toEqual([{ rule: 1, file: "src/a.svelte", before: 2, after: 3, isNew: false }]);
    expect(parsed.violations).toHaveLength(3);
  });

  it("--list --rule prints every hit of one rule", () => {
    run("--baseline");
    const r = run("--list", "--rule", "1");
    expect(r.out).toContain("src/a.svelte:1:");
    expect(r.out.match(/rule 1  /g)?.length).toBe(2);
  });

  it("rejects an unknown flag with exit 2", () => {
    expect(run("--nope").code).toBe(2);
  });

  it("skips tests, declaration files and generated files", () => {
    write("src/b.test.ts", 'export const c = "text-amber-400";\n');
    write("src/__tests__/c.ts", 'export const c = "text-amber-400";\n');
    write("src/d.d.ts", 'declare const c = "text-amber-400";\n');
    write("src/e.ts", '// @generated\nexport const c = "text-amber-400";\n');
    write("src/f.ts", 'export const c = "text-amber-400";\n');
    const { violations } = lintRepo({ root: dir });
    expect(violations.filter((x) => x.rule === 3).map((x) => x.file)).toEqual(["src/f.ts"]);
  });

  it("reads a source directory named coverage (it was skipped by name, which hid src/lib/coverage/format.ts), and still skips node_modules", () => {
    write("src/lib/coverage/format.ts", 'export const hit = "bg-emerald-500/15";\n');
    write("src/lib/node_modules/x.ts", 'export const hit = "bg-emerald-500/15";\n');
    const { violations } = lintRepo({ root: dir });
    expect(violations.filter((x) => x.rule === 3).map((x) => x.file)).toEqual(["src/lib/coverage/format.ts"]);
  });

  it("holds a stylesheet to the ratchet: a planted violation in app.css fails the run, and passes once it is removed", () => {
    write("src/app.css", ".gp-a {\n  transition: opacity var(--gp-dur-fast);\n}\n");
    git("add", "-A");
    git("commit", "-q", "-m", "css");
    expect(run("--baseline").code).toBe(0);
    expect(run().code).toBe(0);
    write("src/app.css", ".gp-a {\n  transition: opacity 120ms;\n  font-size: 12px;\n}\n");
    const planted = run();
    expect(planted.code).toBe(1);
    expect(planted.out).toContain("src/app.css:2:3  rule 10");
    expect(planted.out).toContain("src/app.css:3:3  rule 1");
    write("src/app.css", ".gp-a {\n  transition: opacity var(--gp-dur-fast);\n}\n");
    expect(run().code).toBe(0);
  });

  it("counts the gp-* class rules in the baseline, per file, and fails when an undefined class is added", () => {
    write("src/app.css", "@utility gp-card {\n  @apply p-1;\n}\n");
    write("src/b.svelte", '<div class="gp-card">b</div>\n');
    git("add", "-A");
    git("commit", "-q", "-m", "gp");
    expect(run("--baseline").code).toBe(0);
    write("src/b.svelte", '<div class="gp-card gp-ghost">b</div>\n');
    const r = run();
    expect(r.code).toBe(1);
    expect(r.out).toContain("rule 17  src/b.svelte: 0 -> 1 (new)");
  });
});

describe("design-lint gate (--strict) against a scratch repository", () => {
  let dir = "";
  let logs: string[] = [];

  const git = (...args: string[]) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", ...args], { cwd: dir, encoding: "utf8" }).trim();
  const write = (rel: string, body: string) => {
    mkdirSync(path.dirname(path.join(dir, rel)), { recursive: true });
    writeFileSync(path.join(dir, rel), body);
  };
  const config = (body: object) => write("scripts/design-lint.config.json", JSON.stringify(body));
  const run = (...args: string[]) => {
    logs = [];
    const code = main(["--root", dir, ...args]);
    return { code, out: logs.join("\n") };
  };
  const BRAND = '<svg><stop stop-color="#ff8800" /></svg>\n';
  const allowBrand = { rule: 4, file: "src/brand.svelte", reason: "Brand art with no token." };

  beforeEach(() => {
    dir = mkdtempSync(path.join(tmpdir(), "design-lint-gate-"));
    logs = [];
    vi.spyOn(console, "log").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
    vi.spyOn(console, "error").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
    git("init", "-q");
    write("src/brand.svelte", BRAND);
    write("src/clean.svelte", '<p class="text-xs">ok</p>\n');
    git("add", "-A");
    git("commit", "-q", "-m", "seed");
  });

  afterEach(() => {
    vi.restoreAllMocks();
    rmSync(dir, { recursive: true, force: true });
  });

  it("fails on a violation that is in the baseline but not allow-listed, which the ratchet alone lets through", () => {
    run("--baseline");
    expect(run().code).toBe(0);
    const strict = run("--strict");
    expect(strict.code).toBe(1);
    expect(strict.out).toContain("outside the allow-list");
    expect(strict.out).toContain("src/brand.svelte:1:");
  });

  it("reports an allow-listed violation as allowed, with its reason, and passes", () => {
    config({ allow: [allowBrand] });
    run("--baseline");
    const r = run("--strict");
    expect(r.code).toBe(0);
    expect(r.out).toContain("allowed (1");
    expect(r.out).toContain("rule  4  src/brand.svelte x1");
    expect(r.out).toContain("Brand art with no token.");
    const json = JSON.parse((run("--strict", "--json"), logs.join("")));
    expect(json.ok).toBe(true);
    expect(json.allowed).toHaveLength(1);
    expect(json.open).toEqual([]);
  });

  it("holds an allow-listed file to the ratchet: it may not gain a violation", () => {
    config({ allow: [allowBrand] });
    run("--baseline");
    write("src/brand.svelte", `${BRAND}<svg><stop stop-color="#001122" /></svg>\n`);
    const r = run("--strict");
    expect(r.code).toBe(1);
    expect(r.out).toContain("rule 4  src/brand.svelte: 1 -> 2");
  });

  it("allows one rule of one file only: another rule in the same file is open", () => {
    config({ allow: [allowBrand] });
    write("src/brand.svelte", `${BRAND}<p class="text-[10px]">x</p>\n`);
    git("add", "-A");
    run("--baseline", "--allow-dirty");
    const r = run("--strict");
    expect(r.code).toBe(1);
    expect(r.out).toContain("rule 1");
  });

  it("fails on an allow entry that no longer matches a violation, so an exemption cannot outlive its cause", () => {
    config({ allow: [allowBrand] });
    run("--baseline");
    write("src/brand.svelte", '<svg><stop stop-color="var(--c-accent)" /></svg>\n');
    const r = run("--strict");
    expect(r.code).toBe(1);
    expect(r.out).toContain("stale config entry");
    expect(r.out).toContain("rule 4 src/brand.svelte no longer has a violation");
  });

  it("passes a deferred file under the ratchet and reports it as deferred, and fails when its count rises", () => {
    config({ deferred: [{ file: "src/brand.svelte", rules: [4], owner: "lane X", reason: "being rewritten" }] });
    run("--baseline");
    const ok = run("--strict");
    expect(ok.code).toBe(0);
    expect(ok.out).toContain("deferred (1");
    expect(ok.out).toContain("lane X");
    write("src/brand.svelte", `${BRAND}<svg><stop stop-color="#001122" /></svg>\n`);
    expect(run("--strict").code).toBe(1);
  });

  it("is not a gate without --strict: the same tree passes the ratchet", () => {
    run("--baseline");
    expect(run().code).toBe(0);
    expect(run("--strict").code).toBe(1);
  });

  it("refuses a config entry without a reason, with exit 2 rather than silently allowing", () => {
    config({ allow: [{ rule: 4, file: "src/brand.svelte", reason: "  " }] });
    run("--baseline");
    const r = run("--strict");
    expect(r.code).toBe(2);
    expect(r.out).toContain("non-empty reason");
  });

  it("classifies each violation into exactly one bucket", () => {
    const v = (rule: number, file: string) => ({ rule, file, line: 1, col: 1, message: "m" });
    const verdict = classifyViolations([v(4, "a"), v(4, "b"), v(3, "c"), v(1, "a")], {
      allow: [{ rule: 4, file: "a", reason: "r" }],
      deferred: [{ file: "c", rules: [3], owner: "o", reason: "r" }],
    });
    expect(verdict.allowed.map((x) => x.file)).toEqual(["a"]);
    expect(verdict.deferred.map((x) => x.file)).toEqual(["c"]);
    expect(verdict.open.map((x) => `${x.rule}:${x.file}`)).toEqual(["4:b", "1:a"]);
    expect(verdict.stale).toEqual([]);
  });
});

describe("the committed gate config", () => {
  const repoRoot = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
  const configFile = path.join(repoRoot, "scripts", "design-lint.config.json");

  it("names a reason for every entry, and its files exist", () => {
    const cfg = readGateConfig(configFile);
    for (const e of cfg.allow) {
      expect(e.reason.length).toBeGreaterThan(20);
      expect(existsSync(path.join(repoRoot, e.file))).toBe(true);
    }
    for (const e of cfg.deferred) expect(e.owner).not.toBe("");
  });

  it("allow-lists nothing but the brand marks (rule 4), the model picker's invisible native select (rule 12), Firebase's own word \"project\" two agent prompts and the embedded browser's reload (rule 14)", () => {
    const cfg = readGateConfig(configFile);
    expect(cfg.allow.map((e) => `${e.rule}:${e.file}${e.term ? `:${e.term}` : ""}`)).toEqual([
      "4:src/lib/components/Logo.svelte",
      "4:src/lib/components/files/MarkDevLogo.svelte",
      "14:src/lib/components/FirebasePanel.svelte:project",
      "14:src/lib/workbench/taskCompose.ts:snake_case identifier",
      "14:src/lib/secrets/agentPrompt.ts:project",
      "14:src/lib/components/BrowserSession.svelte:Reload",
      "12:src/lib/components/HarnessBadge.svelte:<select>",
    ]);
  });

  // Lints every file in the tree; see WHOLE_TREE_LINT_MS for the measured times.
  it("passes the strict gate on this tree", () => {
    const logs: string[] = [];
    const spy = vi.spyOn(console, "log").mockImplementation((...a: unknown[]) => void logs.push(a.join(" ")));
    try {
      expect(main(["--strict"])).toBe(0);
    } finally {
      spy.mockRestore();
    }
    expect(logs.join("\n")).toContain("allowed (");
  }, WHOLE_TREE_LINT_MS);
});

describe("design-lint rule 24: translucent muted text", () => {
  const rule24Svelte = (src: string, file = "src/lib/components/Sample.svelte") =>
    lintSource(file, src).filter((v) => v.rule === 24);
  const rule24Css = (src: string, file = "src/lib/styles/sample.css") =>
    lintSource(file, src).filter((v) => v.rule === 24);

  it("flags translucent Tailwind text-textMuted opacity modifiers in Svelte markup and @apply", () => {
    expect(rule24Svelte('<span class="text-textMuted/65">Viewed</span>')).toHaveLength(1);
    expect(rule24Svelte('<input class="placeholder:text-textMuted/70" />')).toHaveLength(1);
    expect(rule24Svelte('<span class="text-textMuted/[0.55] text-textMuted/[60%]">Muted</span>')).toHaveLength(2);
    expect(rule24Css(".muted { @apply text-textMuted/65; }")).toHaveLength(1);
  });

  it("flags CSS color declarations applying alpha to --c-text-muted", () => {
    expect(rule24Svelte("<style>.line { color: rgb(var(--c-text-muted) / .65); }</style>")).toHaveLength(1);
    expect(rule24Svelte("<style>.p::placeholder { color: rgb(var(--c-text-muted) / 0.7); } .d { color: rgb(var(--c-text-muted) / 55%); }</style>")).toHaveLength(2);
    expect(rule24Svelte('<span style="color: rgb(var(--c-text-muted) / 0.65)">x</span>')).toHaveLength(1);
    expect(rule24Css(".muted { color: rgb(var(--c-text-muted) / 0.55); }")).toHaveLength(1);
  });

  it("allows opaque muted text and full-opacity modifiers", () => {
    expect(rule24Svelte('<span class="text-textMuted text-textMuted/100 text-textMuted/[1] text-textMuted/[100%]">Ok</span>')).toEqual([]);
    expect(rule24Svelte("<style>.a { color: rgb(var(--c-text-muted)); } .b { color: rgb(var(--c-text-muted) / 1); } .c { color: rgb(var(--c-text-muted) / 100%); }</style>")).toEqual([]);
    expect(rule24Css(".a { color: rgb(var(--c-text-muted)); }")).toEqual([]);
  });

  it("ignores non-text background and border declarations using translucent --c-text-muted", () => {
    expect(
      rule24Svelte(
        "<style>.bar { background: rgb(var(--c-text-muted) / 0.55); background-image: radial-gradient(circle, rgb(var(--c-text-muted) / 0.08) 1px, transparent 1px); border-color: rgb(var(--c-text-muted) / 0.35); }</style>",
      ),
    ).toEqual([]);
    expect(rule24Css(".thumb { background: rgb(var(--c-text-muted) / 0.55); background-color: rgb(var(--c-text-muted) / 0.28); }")).toEqual([]);
  });
});

describe("the committed baseline", () => {
  const baseline = readBaseline(DEFAULT_BASELINE_FILE);
  const repoRoot = path.resolve(fileURLToPath(new URL("..", import.meta.url)));

  it("is well formed: every rule present, totals equal the sum of the files, a full commit sha, and the retake note", () => {
    expect(Object.keys(baseline.rules).map(Number)).toEqual(RULES.map((r) => r.id));
    for (const rule of Object.values(baseline.rules)) {
      expect(rule.total).toBe(Object.values(rule.files).reduce((a, b) => a + b, 0));
    }
    expect(baseline.commit).toMatch(/^[0-9a-f]{40}$/);
    expect(baseline.retake).toContain("BASE_SHA");
  });

  it("matches a fresh run exactly when src/ is unchanged since the baseline commit, and otherwise never rises above it", () => {
    const fresh = countViolations(lintRepo({ root: repoRoot }).violations);
    const cmp = compareToBaseline(fresh, baseline);
    expect(cmp.increases).toEqual([]);
    const diff = spawnSync("git", ["diff", "--quiet", baseline.commit, "--", "src"], { cwd: repoRoot });
    if (diff.status === 0) {
      // Nothing under src/ moved since the baseline was taken: the counts must be identical,
      // so a stale baseline (a rule changed without retaking it) cannot hide a regression.
      expect(cmp.decreases).toEqual([]);
    }
  }, WHOLE_TREE_LINT_MS);
});
