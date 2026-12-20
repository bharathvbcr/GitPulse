// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Appearance } from "../ui/color/derive";

export const BRANCH_PALETTE = [
  "#00E5FF", // Electric Cyan
  "#B388FF", // Vivid Violet
  "#FF9100", // Neon Amber / Orange
  "#00E676", // Emerald Neon Green
  "#FF4081", // Hot Pink / Rose
  "#2979FF", // Royal Azure Blue
  "#FFD600", // Vivid Gold
  "#FF5252", // Coral Red
  "#1DE9B6", // Mint Teal
  "#7C4DFF", // Deep Indigo
  "#AEEA00", // Electric Lime
  "#E040FB", // Bright Lilac
];

/** Contrast-tuned branch lane colors for light/paper surfaces (>= 4.5:1 on light ground). */
export const BRANCH_PALETTE_LIGHT = [
  "#007791", // Deep Cyan
  "#6B3FA0", // Deep Violet
  "#B85600", // Burnt Amber
  "#0B7A43", // Forest Emerald
  "#B81D53", // Deep Rose
  "#1352C4", // Cobalt Blue
  "#8A6A00", // Ochre Gold
  "#B82525", // Crimson
  "#00796B", // Deep Teal
  "#4A26AB", // Royal Indigo
  "#4B7800", // Olive Moss
  "#8E1EA8", // Deep Plum
];

export function branchPaletteFor(appearance: Appearance): readonly string[] {
  return appearance === "light" ? BRANCH_PALETTE_LIGHT : BRANCH_PALETTE;
}

export function getBranchColor(colorIndex: number, appearance: Appearance = "dark"): string {
  const palette = branchPaletteFor(appearance);
  // ±Infinity slips past the NaN check and poisons the modulo (Infinity % n
  // is NaN), which used to hand strokeStyle an undefined and silently inherit
  // whatever colour the previous edge left behind.
  if (!Number.isFinite(colorIndex) || colorIndex < 0) return palette[0];
  return palette[colorIndex % palette.length];
}

