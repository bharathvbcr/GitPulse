// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { storableAddress } from "./browserSession";
import { leafMetaForTab } from "../terminal/reloadRestore";
import { parsePersistedLeaves } from "../terminal/splitTree";
import type { TerminalTab } from "../terminal/tabs";

const SITE = "https://someone:secret@example.com/docs/page?token=abc#frag";
const LOCAL = "http://localhost:5173/app?draft=1#top";
const tab = (url: string): TerminalTab => ({ id: "tab-1", launcher: "browser", title: null, url });

describe("the address a split browser tab keeps on disk", () => {
  it("leaves out a website's sign-in, query and fragment, and keeps a local one whole", () => {
    expect(leafMetaForTab(tab(SITE), 0, null).url).toBe("https://example.com/docs/page");
    expect(leafMetaForTab(tab(LOCAL), 0, null).url).toBe(LOCAL);
    expect(JSON.stringify(leafMetaForTab(tab(SITE), 0, null))).not.toMatch(/secret|token|frag/);
  });

  it("cleans a value an earlier build stored whole when it is read", () => {
    const read = (url: string) => parsePersistedLeaves({ "tab-1": { launcher: "browser", slotIndex: 0, url } })["tab-1"];
    expect(read(SITE)?.url).toBe("https://example.com/docs/page");
    expect(read(LOCAL)?.url).toBe(LOCAL);
    expect(read("not an address")?.url).toBeUndefined();
  });

  it("keeps nothing of an address with no origin, or one too long", () => {
    expect(storableAddress("about:blank")).toBeNull();
    expect(storableAddress("")).toBeNull();
    expect(storableAddress(`https://example.com/${"a".repeat(9000)}`)).toBeNull();
  });
});
