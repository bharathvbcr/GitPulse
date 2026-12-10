import { describe, expect, it } from "vitest";
import {
  FALLBACK_HARNESSES,
  findHarness,
  harnessCapabilitySummary,
  harnessCapabilityTags,
  harnessForRecord,
  harnessIconKind,
  harnessShortLabel,
  isValidHarnessId,
  matchesThreadFilter,
  modelCatalogLauncherFor,
  resolveThreadHarnessMeta,
} from "./harnesses";
import type { HarnessDescriptor } from "./types";
import type { ThreadRecord } from "./threads";

const CUSTOM_ACP: HarnessDescriptor = {
  id: "acp:cursor",
  label: "Cursor ACP",
  backend: "acp",
  launcherId: "cursor",
  available: true,
  availabilityNote: null,
  terminalFallback: false,
  capabilities: {
    supportsSsh: false,
    supportsLiveModeSwitch: false,
    supportsResume: false,
    supportsTerminalHandoff: false,
    supportsModelCatalog: false,
  },
};

const AGY_NATIVE_ACP: HarnessDescriptor = {
  id: "agy",
  label: "Antigravity",
  backend: "acp",
  launcherId: null,
  available: true,
  availabilityNote: null,
  terminalFallback: false,
  capabilities: {
    supportsSsh: false,
    supportsLiveModeSwitch: false,
    supportsResume: false,
    supportsTerminalHandoff: false,
    supportsModelCatalog: true,
  },
};

const sampleRecord = (extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key: "t-1",
  sessionId: "mavi-1",
  title: "Refactor registry",
  target: { kind: "local", root: "/code/GitPulse" },
  mode: "ask",
  model: null,
  conversationId: null,
  createdAt: 1,
  lastActivityAt: 1,
  seenAt: 1,
  movedToTerminalAt: null,
  ...extra,
});

describe("mavi harnesses registry helpers", () => {
  it("validates built-in and custom ACP harness ids", () => {
    expect(isValidHarnessId("claude")).toBe(true);
    expect(isValidHarnessId("codex")).toBe(true);
    expect(isValidHarnessId("agy")).toBe(true);
    expect(isValidHarnessId("acp:cursor")).toBe(true);
    expect(isValidHarnessId("acp:my_custom-agent2")).toBe(true);

    expect(isValidHarnessId("")).toBe(false);
    expect(isValidHarnessId("invalid")).toBe(false);
    expect(isValidHarnessId("acp:")).toBe(false);
    expect(isValidHarnessId("acp:Bad Upper")).toBe(false);
  });

  it("defaults legacy thread records without harness metadata to Claude Code", () => {
    const legacy = sampleRecord();
    expect(resolveThreadHarnessMeta(legacy)).toEqual({
      harnessId: "claude",
      backend: "claude",
      launcherId: null,
    });
    const resolved = harnessForRecord(legacy, FALLBACK_HARNESSES);
    expect(resolved.id).toBe("claude");
    expect(resolved.capabilities.supportsSsh).toBe(true);
    expect(resolved.capabilities.supportsLiveModeSwitch).toBe(true);
    expect(resolved.capabilities.supportsTerminalHandoff).toBe(true);
  });

  it("resolves Codex, Antigravity ACP, and custom ACP harnesses with accurate capabilities", () => {
    const registry = [...FALLBACK_HARNESSES.slice(0, 2), AGY_NATIVE_ACP, CUSTOM_ACP];

    const codex = findHarness("codex", registry);
    expect(codex.backend).toBe("codex");
    expect(codex.capabilities.supportsSsh).toBe(false);
    expect(codex.capabilities.supportsLiveModeSwitch).toBe(false);
    expect(codex.capabilities.supportsTerminalHandoff).toBe(false);
    expect(modelCatalogLauncherFor(codex)).toBeNull();

    const agy = findHarness("agy", registry);
    expect(agy.backend).toBe("acp");
    expect(agy.terminalFallback).toBe(false);
    expect(modelCatalogLauncherFor(agy)).toBe("agy");
    expect(harnessCapabilityTags(agy)).toEqual(["Local", "ACP"]);
    expect(harnessCapabilitySummary(agy)).toContain("Native ACP chat");

    const custom = findHarness("acp:cursor", registry);
    expect(custom.launcherId).toBe("cursor");
    expect(harnessIconKind(custom.id)).toBeNull();
    expect(modelCatalogLauncherFor(custom)).toBeNull();
    expect(harnessCapabilityTags(custom)).toEqual(["Local", "ACP"]);
  });

  it("synthesizes a descriptor for removed custom ACP threads so historical records stay readable", () => {
    const removed = sampleRecord({
      harnessId: "acp:legacy-bot",
      backend: "acp",
      launcherId: "legacy-bot",
    });
    const resolved = harnessForRecord(removed, FALLBACK_HARNESSES);
    expect(resolved.id).toBe("acp:legacy-bot");
    expect(resolved.label).toBe("legacy-bot");
    expect(resolved.available).toBe(false);
    expect(resolved.capabilities.supportsSsh).toBe(false);
  });

  it("formats short labels and capability tags for terminal-fallback Antigravity", () => {
    const agyFallback: HarnessDescriptor = {
      ...AGY_NATIVE_ACP,
      terminalFallback: true,
      availabilityNote: "Antigravity ACP mode is unavailable; launches in the terminal dock.",
    };
    expect(agyFallback.terminalFallback).toBe(true);
    expect(harnessCapabilityTags(agyFallback)).toEqual(["Local", "Terminal fallback"]);
    expect(harnessCapabilitySummary(agyFallback)).toContain("terminal dock");
    expect(harnessShortLabel(findHarness("claude", FALLBACK_HARNESSES))).toBe("Claude");
    expect(harnessShortLabel(agyFallback)).toBe("Antigravity");
  });

  it("matches rail filter queries by title, target, status, or harness name/id", () => {
    const rec = sampleRecord({ title: "Fix parser", harnessId: "acp:cursor", backend: "acp", launcherId: "cursor" });
    expect(
      matchesThreadFilter("cursor", {
        title: rec.title,
        targetLabel: "GitPulse",
        statusLabel: "Working",
        harness: CUSTOM_ACP,
      }),
    ).toBe(true);
    expect(
      matchesThreadFilter("acp parser", {
        title: rec.title,
        targetLabel: "GitPulse",
        statusLabel: "Working",
        harness: CUSTOM_ACP,
      }),
    ).toBe(true);
    expect(
      matchesThreadFilter("claude", {
        title: rec.title,
        targetLabel: "GitPulse",
        statusLabel: "Working",
        harness: CUSTOM_ACP,
      }),
    ).toBe(false);
  });
});
