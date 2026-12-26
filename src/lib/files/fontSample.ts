// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Sample lines, best first where two say the same. */
const PANGRAMS = [
  "The quick brown fox jumps over the lazy dog",
  "THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG",
  "the quick brown fox jumps over the lazy dog",
];
const LINES = [
  "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
  "abcdefghijklmnopqrstuvwxyz",
  "0123456789",
  "!?&@#%()[]{}",
  "áéîõü ßøñ",
];

export interface FontSample {
  /** A sentence, when the font has the letters for one. */
  title: string | null;
  lines: string[];
}

/**
 * The sample lines a loaded font draws entirely by itself. A character it lacks
 * comes from the fallback, and two fallbacks this different never give one
 * width, so a line in the wrong font is never shown as this one.
 */
export function fontSample(
  family: string,
  measure: (font: string, text: string) => number = measureText,
): FontSample {
  const draws = (line: string) => {
    // A font without a space glyph still has its letters.
    const text = line.replaceAll(" ", "");
    const [mono, serif] = ["monospace", "serif"].map((fallback) =>
      measure(`100px "${family}", ${fallback}`, text),
    );
    return Math.abs(mono - serif) < 0.5;
  };
  return { title: PANGRAMS.find(draws) ?? null, lines: LINES.filter(draws) };
}

function measureText(font: string, text: string): number {
  const context = document.createElement("canvas").getContext("2d");
  if (!context) return 0;
  context.font = font;
  return context.measureText(text).width;
}
