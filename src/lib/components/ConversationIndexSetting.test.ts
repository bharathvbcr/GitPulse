// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: ConversationIndexSetting } = await import("./ConversationIndexSetting.svelte");

const source = readFileSync(new URL("./ConversationIndexSetting.svelte", import.meta.url), "utf8");

describe("ConversationIndexSetting", () => {
  it("compiles without warnings and reads only an explicit true as on", () => {
    const { warnings } = compile(source, { generate: "client", filename: "ConversationIndexSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("checked={view?.config?.mavi_conversation_index === true}");
    expect(source).toContain("setConversationIndex(read.config?.mavi_conversation_index === true)");
  });

  it("is off until the settings are read, says what is read and kept, and offers to delete it", () => {
    const { body } = render(ConversationIndexSetting, { props: { active: false } });
    const text = body.split(/<!--[^>]*-->/).join("").replace(/\s+/g, " ");
    expect(text).toContain('aria-checked="false"');
    expect(text).toContain("Off by default.");
    expect(text).toContain("CLAUDE_CONFIG_DIR");
    expect(text).toContain("keeps a copy of the messages");
    expect(text).toContain("Turning this off deletes the copy.");
    expect(text).toContain("Delete index</button>");
  });
});
