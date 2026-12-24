// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { reachesReader } from "./onScreen";

interface Fake {
  isConnected?: boolean;
  under?: "hidden" | "inert" | null;
  visible?: boolean;
  modals?: Element[];
  holds?: Element[];
}

/** Just what the check reads of an element. */
function element({ isConnected = true, under = null, visible, modals = [], holds = [] }: Fake = {}): Element {
  return {
    isConnected,
    closest: (selector: string) => {
      const matched = under === "hidden" ? selector.includes(".hidden") : under === "inert" && selector.includes("[inert]");
      return matched ? {} : null;
    },
    checkVisibility: visible === undefined ? undefined : () => visible,
    contains: (other: Element) => holds.includes(other),
    ownerDocument: { querySelectorAll: () => modals },
  } as unknown as Element;
}

describe("a shortcut answers no request that something covers", () => {
  it("answers one that is on screen", () => {
    expect(reachesReader(element())).toBe(true);
    expect(reachesReader(element({ visible: true }))).toBe(true);
  });

  it("answers nothing under another surface, the expanded dock or an undrawn box", () => {
    expect(reachesReader(undefined)).toBe(false);
    expect(reachesReader(element({ isConnected: false }))).toBe(false);
    expect(reachesReader(element({ under: "hidden" }))).toBe(false);
    expect(reachesReader(element({ under: "inert" }))).toBe(false);
    expect(reachesReader(element({ visible: false }))).toBe(false);
  });

  it("answers nothing behind a modal, unless the card is in it or the modal is not shown", () => {
    const modal = element();
    expect(reachesReader(element({ modals: [modal] }))).toBe(false);
    expect(reachesReader(element({ modals: [element({ under: "hidden" })] }))).toBe(true);
    const card = element({ modals: [] });
    const around = element({ holds: [card] });
    (card as unknown as { ownerDocument: unknown }).ownerDocument = { querySelectorAll: () => [around] };
    expect(reachesReader(card)).toBe(true);
  });
});
