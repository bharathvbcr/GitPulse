// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviCopyMessage from "./MaviCopyMessage.svelte";

const source = readFileSync(new URL("./MaviCopyMessage.svelte", import.meta.url), "utf8");
const timeline = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");

describe("MaviCopyMessage", () => {
  it("is a named button that copies through the shared clipboard seam", () => {
    const body = render(MaviCopyMessage, { props: { text: "hello", what: "reply" } }).body;
    expect(body).toMatch(/<button[^>]*type="button"/);
    expect(body).toContain('aria-label="Copy reply"');
    expect(body).toContain('data-testid="mavi-copy-reply"');
    expect(source).toContain("flash.copy(text)");
  });
});

describe("MaviTimeline copy", () => {
  it("makes the whole conversation lane selectable, not only each message", () => {
    expect(timeline).toContain('class="mavi-lane select-text"');
  });

  it("offers Copy on a finished reply with its Markdown source, never on one still streaming", () => {
    const finished = timeline.indexOf("{#if row.item.final && !row.item.streaming}");
    const streaming = timeline.indexOf("{:else}", finished);
    const copy = timeline.indexOf('<MaviCopyMessage text={row.item.text} what="reply" />');
    expect(finished).toBeGreaterThan(-1);
    expect(copy).toBeGreaterThan(finished);
    expect(copy).toBeLessThan(streaming);
  });

  it("offers Copy on the person's own words in both message styles", () => {
    const offered = timeline.match(/<MaviCopyMessage text=\{parts\.body\} what="message" \/>/g) ?? [];
    expect(offered).toHaveLength(2);
  });
});
