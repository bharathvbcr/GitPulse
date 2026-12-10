import { describe, expect, it } from "vitest";
import {
  isSurfaceShortcutEligible,
  isSurfaceShortcutVisible,
  type GuardDocumentLike,
  type GuardElementLike,
} from "./shortcutGuards";

function el(opts: {
  tagName?: string;
  isContentEditable?: boolean;
  matchesClosest?: string[];
} = {}): GuardElementLike {
  const selectors = opts.matchesClosest ?? [];
  return {
    tagName: opts.tagName ?? "DIV",
    isContentEditable: opts.isContentEditable ?? false,
    closest(selector: string) {
      return selectors.some((s) => selector.includes(s)) ? {} : null;
    },
  };
}

function doc(hasModal: boolean): GuardDocumentLike {
  return {
    querySelector: () => (hasModal ? {} : null),
  };
}

describe("shortcutGuards", () => {
  it("blocks shortcuts when root is missing, inside .hidden/[hidden]/[inert], or behind a modal", () => {
    expect(isSurfaceShortcutVisible(null, doc(false))).toBe(false);
    expect(isSurfaceShortcutVisible(el({ matchesClosest: [".hidden"] }), doc(false))).toBe(false);
    expect(isSurfaceShortcutVisible(el({ matchesClosest: ["[hidden]"] }), doc(false))).toBe(false);
    expect(isSurfaceShortcutVisible(el({ matchesClosest: ["[inert]"] }), doc(false))).toBe(false);
    expect(isSurfaceShortcutVisible(el(), doc(true))).toBe(false);
    expect(isSurfaceShortcutVisible(el(), doc(false))).toBe(true);
  });

  it("blocks typing targets, terminal dock, and dialogs while allowing document.body when surface is visible", () => {
    const visibleRoot = el();
    const cleanDoc = doc(false);

    expect(isSurfaceShortcutEligible(visibleRoot, el({ tagName: "BODY" }), cleanDoc)).toBe(true);
    expect(isSurfaceShortcutEligible(visibleRoot, el({ tagName: "INPUT" }), cleanDoc)).toBe(false);
    expect(isSurfaceShortcutEligible(visibleRoot, el({ tagName: "TEXTAREA" }), cleanDoc)).toBe(false);
    expect(isSurfaceShortcutEligible(visibleRoot, el({ tagName: "SELECT" }), cleanDoc)).toBe(false);
    expect(isSurfaceShortcutEligible(visibleRoot, el({ isContentEditable: true }), cleanDoc)).toBe(false);
    expect(isSurfaceShortcutEligible(visibleRoot, el({ matchesClosest: ["[data-terminal-dock]"] }), cleanDoc)).toBe(false);
    expect(isSurfaceShortcutEligible(visibleRoot, el({ matchesClosest: ["[role='dialog']"] }), cleanDoc)).toBe(false);
    expect(isSurfaceShortcutEligible(visibleRoot, el({ matchesClosest: ["[role='alertdialog']"] }), cleanDoc)).toBe(false);
    expect(isSurfaceShortcutEligible(el({ matchesClosest: [".hidden"] }), el({ tagName: "BODY" }), cleanDoc)).toBe(false);
  });

  it("queries for alertdialog in addition to dialog when checking modal visibility", () => {
    const queried: string[] = [];
    const spyingDoc: GuardDocumentLike = {
      querySelector(selector: string) {
        queried.push(selector);
        return selector.includes('[role="alertdialog"]') ? {} : null;
      },
    };
    expect(isSurfaceShortcutVisible(el(), spyingDoc)).toBe(false);
    expect(queried[0]).toContain('[role="alertdialog"]');
  });
});
