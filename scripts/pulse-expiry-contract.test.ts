// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const read = (file: string) => readFileSync(new URL(`../${file}`, import.meta.url), "utf8");

function number(file: string, pattern: RegExp): number {
  const found = pattern.exec(read(file));
  expect(found, `${file} no longer matches ${pattern}`).not.toBeNull();
  return Number(found![1]!.replaceAll("_", ""));
}

describe("host-load pulse resend and expiry", () => {
  it("sends a steady host's pulse before the page takes silence for a stopped sensor", () => {
    const expiry = number("src/lib/ui/appearance/wallpaperMotion.ts", /export const PULSE_EXPIRY_MS = ([\d_]+);/);
    const sampler = "src-tauri/src/sysload/sampler.rs";
    const resend = number(sampler, /pub const PULSE_RESEND_AFTER: Duration = Duration::from_millis\(([\d_]+)\);/);
    // A quiet window samples at this, the slowest rate one on screen gets, and
    // a pulse can only go on a tick. The longest silence is a pulse held back
    // just under the limit, then one such sleep: active work ending on that
    // tick moves the sampler from its faster rate to this one.
    const tick = number(sampler, /pub const CALM_ACTIVE_CADENCE_MS: u64 = ([\d_]+);/);
    expect(resend + tick).toBeLessThan(expiry);
  });
});
