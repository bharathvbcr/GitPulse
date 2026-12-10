import { describe, expect, it } from "vitest";
import {
  analysisSuiteStatusChip,
  codeMapStatusChip,
  DEFAULT_TERMINOLOGY_MODE,
  isTerminologyMode,
  noSymbolDefinitionMessage,
  outlineToggleTitle,
  policyStatusChip,
  productCopy,
  symbolCallersTooltip,
  TERMINOLOGY_OPTIONS,
} from "./productCopy";

const REGULATED_JARGON = /\b(DevCouncil|DevMap|Lappi|Pure-ODB|waylode-ptyd|TF-IDF|Mavi|Manvi|reflog)\b/i;

function collectStrings(value: unknown, skipKeys: ReadonlySet<string> = new Set()): string[] {
  if (typeof value === "string") return [value];
  if (Array.isArray(value)) return value.flatMap((entry) => collectStrings(entry, skipKeys));
  if (value && typeof value === "object") {
    return Object.entries(value as Record<string, unknown>).flatMap(([key, entry]) =>
      skipKeys.has(key) ? [] : collectStrings(entry, skipKeys),
    );
  }
  return [];
}

describe("productCopy", () => {
  it("defaults to plain language mode", () => {
    expect(DEFAULT_TERMINOLOGY_MODE).toBe("plain");
    expect(productCopy().mode).toBe("plain");
    expect(isTerminologyMode("plain")).toBe(true);
    expect(isTerminologyMode("technical")).toBe(true);
    expect(isTerminologyMode("other")).toBe(false);
    expect(isTerminologyMode(null)).toBe(false);
  });

  it("exposes plain-language labels by default and technical labels on opt-in", () => {
    const plain = productCopy("plain");
    const tech = productCopy("technical");

    expect(plain.views.maviLabel).toBe("Threads");
    expect(tech.views.maviLabel).toBe("Mavi");

    expect(plain.names.codeMapTitle).toBe("Code map");
    expect(tech.names.codeMapTitle).toBe("DevMap");

    expect(plain.names.policyChecks).toBe("Policy checks");
    expect(tech.names.policyChecks).toBe("Manvi");

    expect(plain.commitTypeHelperSettings.heading).toBe("Commit type helper");
    expect(tech.commitTypeHelperSettings.heading).toBe("Lappi");

    expect(plain.conflictEditor.proposalsSummary).toBe("Saved conflict proposals");
    expect(tech.conflictEditor.proposalsSummary).toBe("Pure-ODB conflict proposals");

    expect(plain.reflog.headerPrefix).toBe("Branch movement log");
    expect(tech.reflog.headerPrefix).toBe("HEAD's reflog");

    expect(plain.palette.workspaceHint).not.toContain("TF-IDF");
    expect(tech.palette.workspaceHint).toContain("TF-IDF");

    expect(plain.names.terminalHostCode).toBeNull();
    expect(tech.names.terminalHostCode).toBe("waylode-ptyd");
  });

  it("keeps regulated codenames, systems jargon, and legacy GitPulse strings out of plain mode", () => {
    const plain = productCopy("plain");
    // `legacyExtension` is the explicit theme-import compatibility documentation.
    const strings = collectStrings(plain, new Set(["legacyExtension"]));
    for (const text of strings) {
      expect(text, `unexpected jargon in plain mode: ${text}`).not.toMatch(REGULATED_JARGON);
      expect(text, `unexpected legacy gitpulse string: ${text}`).not.toMatch(/gitpulse/i);
    }
  });

  it("keeps legacy GitPulse strings out of technical mode except explicit theme-import compatibility", () => {
    const tech = productCopy("technical");
    const strings = collectStrings(tech, new Set(["legacyExtension"]));
    for (const text of strings) {
      expect(text, `unexpected legacy gitpulse string in technical mode: ${text}`).not.toMatch(/gitpulse/i);
    }
    expect(tech.themeFiles.legacyExtension).toBe(".gitpulse-theme.json");
  });

  it("formats dynamic helper strings according to the active terminology mode", () => {
    expect(noSymbolDefinitionMessage("parseArgs", "plain")).toBe('No code map definition found for "parseArgs".');
    expect(noSymbolDefinitionMessage("parseArgs", "technical")).toBe('No DevMap definition found for "parseArgs".');

    expect(symbolCallersTooltip("parseArgs", "plain")).toBe("Code map callers / callees for parseArgs");
    expect(symbolCallersTooltip("parseArgs", "technical")).toBe("DevMap callers / callees for parseArgs");

    expect(outlineToggleTitle(4, "plain")).toBe("Toggle code map symbol outline rail (4 symbols)");
    expect(outlineToggleTitle(4, "technical")).toBe("Toggle DevMap symbol outline rail (4 symbols)");

    expect(analysisSuiteStatusChip(3, 4, "plain")).toBe("Code map 3/4");
    expect(analysisSuiteStatusChip(3, 4, "technical")).toBe("DevCouncil 3/4");

    expect(codeMapStatusChip(true, "plain")).toBe("Code map Ready");
    expect(codeMapStatusChip(false, "technical")).toBe("DevMap Missing");

    expect(policyStatusChip(true, "plain")).toBe("Policy Ready");
    expect(policyStatusChip(false, "technical")).toBe("manvi Missing");
  });

  it("offers both terminology options for Settings and Walkthrough", () => {
    expect(TERMINOLOGY_OPTIONS.map((opt) => opt.value)).toEqual(["plain", "technical"]);
    expect(TERMINOLOGY_OPTIONS[0].label).toBe("Plain language");
    expect(TERMINOLOGY_OPTIONS[1].label).toBe("Technical (Git & CLI names)");
    expect(TERMINOLOGY_OPTIONS[1].compactLabel).toBe("Technical names");
  });
});
