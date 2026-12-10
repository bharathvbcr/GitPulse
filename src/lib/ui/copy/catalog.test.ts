import { describe, expect, it } from "vitest";
import { BANNED_UI_TERMS, findBannedTerms } from "./vocabulary";
import {
  COPY_CATALOG,
  EXTERNAL_TOOLS,
  PRODUCT_BRAND,
  collectCatalogEntries,
} from "./catalog";

describe("typed copy catalog", () => {
  it("exports Waylode as PRODUCT_BRAND and preserves Manvi as an external tool", () => {
    expect(PRODUCT_BRAND).toBe("Waylode");
    expect(EXTERNAL_TOOLS.manvi).toBe("Manvi");
    expect(EXTERNAL_TOOLS.manviPolicy).toBe("Manvi policy");
  });

  it("registers a non-empty set of catalog entries across all domains", () => {
    const entries = collectCatalogEntries();
    expect(entries.length).toBeGreaterThan(30);
    const keys = entries.map((e) => e.key);
    expect(keys.some((k) => k.startsWith("navigation."))).toBe(true);
    expect(keys.some((k) => k.startsWith("settings."))).toBe(true);
    expect(keys.some((k) => k.startsWith("agents."))).toBe(true);
    expect(keys.some((k) => k.startsWith("conflicts."))).toBe(true);
    expect(keys.some((k) => k.startsWith("history."))).toBe(true);
    expect(keys.some((k) => k.startsWith("dialogs."))).toBe(true);
    expect(keys.some((k) => k.startsWith("agentPrompts."))).toBe(true);
  });

  it("contains zero banned UI terms across every registered catalog entry", () => {
    const entries = collectCatalogEntries();
    const failures: string[] = [];
    for (const entry of entries) {
      const hits = findBannedTerms(entry.text, BANNED_UI_TERMS);
      if (hits.length > 0) {
        failures.push(
          `${entry.key}: matched [${hits.map((h) => h.term).join(", ")}] in ${JSON.stringify(entry.text)}`,
        );
      }
    }
    expect(failures).toEqual([]);
  });

  it("interpolates PRODUCT_BRAND in dialogs and agent prompts", () => {
    expect(COPY_CATALOG.dialogs.confirmUninstall("devmap").message).toContain(`${PRODUCT_BRAND}-owned devmap binary`);
    expect(COPY_CATALOG.dialogs.handoff.unknownConversation).toContain(PRODUCT_BRAND);
    expect(COPY_CATALOG.agentPrompts.unsavedTaskDraftHeading).toBe(`# Unsaved ${PRODUCT_BRAND} task draft`);
    expect(COPY_CATALOG.agentPrompts.mailboxNoHook("")).toContain(`No ${PRODUCT_BRAND} hook`);
    expect(COPY_CATALOG.agentPrompts.collaborationInbox("t-1")).toContain(`${PRODUCT_BRAND} inbox thread "t-1"`);
    expect(COPY_CATALOG.agentPrompts.selectionOmittedAll(4)).toBe(`[${PRODUCT_BRAND}: 4 lines not included]`);
    expect(COPY_CATALOG.conflicts.proposals.title).toBe(`${PRODUCT_BRAND} conflict proposals`);
  });
});
