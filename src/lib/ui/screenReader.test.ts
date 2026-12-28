// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import {
  SCREEN_READER_ATTRIBUTE,
  applyScreenReaderAttribute,
  osScreenReaderState,
  resolveScreenReaderActive,
  screenReaderActive,
  setOsScreenReaderState,
} from "./screenReader";

describe("screenReader mode resolution", () => {
  beforeEach(() => {
    interfaceStore.setScreenReaderMode("auto");
    setOsScreenReaderState("inactive");
  });

  it("resolves auto, on, and off modes accurately against OS state", () => {
    expect(resolveScreenReaderActive("auto", "inactive")).toBe(false);
    expect(resolveScreenReaderActive("auto", "unknown")).toBe(false);
    expect(resolveScreenReaderActive("auto", "active")).toBe(true);
    expect(resolveScreenReaderActive("on", "inactive")).toBe(true);
    expect(resolveScreenReaderActive("on", "unknown")).toBe(true);
    expect(resolveScreenReaderActive("off", "active")).toBe(false);
    expect(resolveScreenReaderActive("off", "inactive")).toBe(false);
  });

  it("derives screenReaderActive reactively from OS detection and Settings override", () => {
    expect(get(screenReaderActive)).toBe(false);

    setOsScreenReaderState("active");
    expect(get(osScreenReaderState)).toBe("active");
    expect(get(screenReaderActive)).toBe(true);

    interfaceStore.setScreenReaderMode("off");
    expect(get(screenReaderActive)).toBe(false);

    setOsScreenReaderState("inactive");
    interfaceStore.setScreenReaderMode("on");
    expect(get(screenReaderActive)).toBe(true);
  });

  it("stamps and clears data-screen-reader attribute on the target element", () => {
    const attrs = new Map<string, string>();
    const target = {
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
    };

    applyScreenReaderAttribute(true, target);
    expect(attrs.get(SCREEN_READER_ATTRIBUTE)).toBe("on");

    applyScreenReaderAttribute(false, target);
    expect(attrs.has(SCREEN_READER_ATTRIBUTE)).toBe(false);
  });
});
