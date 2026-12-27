// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const source = readFileSync(new URL("./CrashReportDialog.svelte", import.meta.url), "utf8");

describe("CrashReportDialog keyboard accessibility", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "CrashReportDialog.svelte" });
    expect(warnings).toEqual([]);
  });

  it("moves focus into the dialog on open instead of leaving it behind the scrim", () => {
    expect(source).not.toContain("autofocus: false");
    expect(source).toContain("bind:this={titleInputEl}");
    // Actions run child first, then in attribute order. A trap on an inner
    // element, or ahead of the portal, focuses the title and then loses it when
    // the portal moves the subtree to <body>.
    expect(source).toMatch(
      /use:portal=\{"body"\}\s+use:trapFocus=\{\{ initial: \(\) => titleInputEl \?\? null \}\}\s+role="dialog"/,
    );
    expect(source.match(/use:trapFocus/g)).toHaveLength(1);
  });

  it("brings focus back inside when a step change or a request takes the focused control away", () => {
    const effect = source.match(/\$effect\(\(\) => \{[\s\S]*?\n {2}\}\);/)?.[0] ?? "";
    expect(effect).toContain("void [step, postAnyway, busy];");
    expect(effect).toContain('dialogEl.contains(active) && !active.matches(":disabled")');
    expect(effect).toContain("(busy ? dialogEl : (titleInputEl ?? dialogEl)).focus();");
    expect(source).toMatch(/bind:this=\{dialogEl\}\s+use:portal/);
  });

  it("closes without sending on Escape, except while a request is in flight", () => {
    expect(source).toContain('import { isDialogEscape } from "../keyboard/dialogEscape"');
    expect(source).toContain("onkeydown={onDialogKeydown}");
    expect(source).toMatch(/if \(busy \|\| !isDialogEscape\(event\)\) return;/);
    expect(source).toContain("void resolve(false);");
  });
});
