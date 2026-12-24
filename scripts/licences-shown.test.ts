// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

const read = (file: string) => readFileSync(path.resolve(import.meta.dirname, "..", file), "utf8");

/** MIT asks that its notice goes with every copy, and the terminal engine is shipped as one compiled file. */
describe("the licences of what the terminal engine is made from", () => {
  const notice = read("NOTICE");
  const provenance = read("crates/waylode-term/vt/PROVENANCE.md");

  it("name every holder, and what was taken", () => {
    for (const holder of ["Stencil Labs, Inc.", "The xterm.js authors", "SourceLair Private Company", "Christopher Jeffrey"]) {
      expect(notice).toContain(holder);
      expect(provenance).toContain(holder);
    }
    expect(notice).toMatch(/parser's states/);
    expect(provenance).toContain("Permission is hereby granted, free of charge");
  });

  it("are in the app, not only in the repository", () => {
    const shown = read("src/lib/components/LicencesSetting.svelte");
    expect(shown).toContain('import("../../../NOTICE?raw")');
    expect(shown).toContain('import("../../../crates/waylode-term/vt/PROVENANCE.md?raw")');
    expect(read("src/lib/components/SettingsModal.svelte")).toContain("<LicencesSetting />");
  });
});
