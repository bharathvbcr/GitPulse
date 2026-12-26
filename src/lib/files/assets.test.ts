// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  AUTO_PREVIEW_BYTES,
  MAX_PREVIEW_BYTES,
  decodeModelPayload,
  decodeTexturePayload,
  listingSummary,
  previewPlan,
} from "./assets";

function texture(width: number, height: number, pixels: number): ArrayBuffer {
  const buffer = new ArrayBuffer(8 + pixels);
  const view = new DataView(buffer);
  view.setUint32(0, width, true);
  view.setUint32(4, height, true);
  if (pixels > 0) view.setUint8(8, 200);
  return buffer;
}

describe("previewPlan", () => {
  it("loads small previews, asks before large ones and refuses past the backend's cap", () => {
    const at = (size_bytes: number) => previewPlan({ preview: "audio", size_bytes });
    expect(at(AUTO_PREVIEW_BYTES)).toBe("auto");
    expect(at(AUTO_PREVIEW_BYTES + 1)).toBe("ask");
    expect(at(MAX_PREVIEW_BYTES)).toBe("ask");
    expect(at(MAX_PREVIEW_BYTES + 1)).toBe("too_large");
    expect(previewPlan({ preview: "none", size_bytes: 1 })).toBe("none");
  });

  it("agrees with the cap Rust enforces", () => {
    const rust = readFileSync("src-tauri/src/engine/asset_read.rs", "utf8");
    expect(rust).toContain("MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;");
    expect(MAX_PREVIEW_BYTES).toBe(64 * 1024 * 1024);
  });
});

describe("decodeTexturePayload", () => {
  it("reads the size and the pixels", () => {
    const decoded = decodeTexturePayload(texture(2, 1, 8));
    expect([decoded.width, decoded.height, decoded.rgba.length, decoded.rgba[0]]).toEqual([2, 1, 8, 200]);
  });

  it("refuses a payload whose size disagrees with its header", () => {
    for (const bad of [new ArrayBuffer(4), texture(0, 0, 0), texture(2, 2, 8), texture(1, 1, 8)]) {
      expect(() => decodeTexturePayload(bad)).toThrow("Couldn't read this texture.");
    }
  });
});

describe("decodeModelPayload", () => {
  const payload = (vertices: number, bytes: number, zUp = 0) => {
    const buffer = new ArrayBuffer(8 + bytes);
    new DataView(buffer).setUint32(0, vertices, true);
    new DataView(buffer).setUint32(4, zUp, true);
    return buffer;
  };

  it("splits the payload where Rust joined it", () => {
    const buffer = payload(3, 60, 1);
    new DataView(buffer).setFloat32(8 + 8 * 4, 2.5, true);
    new Uint8Array(buffer)[8 + 36] = 0x81;
    new Uint8Array(buffer)[8 + 59] = 255;
    const model = decodeModelPayload(buffer);
    expect(model.zUp).toBe(true);
    expect([model.positions.length, model.normals.length, model.colors.length]).toEqual([9, 12, 12]);
    expect([model.positions[8], model.normals[0], model.colors[11]]).toEqual([2.5, -127, 255]);
  });

  it("refuses an empty model, a partial triangle and a size that disagrees", () => {
    for (const bad of [new ArrayBuffer(4), payload(0, 0), payload(4, 80), payload(3, 59)]) {
      expect(() => decodeModelPayload(bad)).toThrow("Couldn't read this model.");
    }
  });
});

describe("listingSummary", () => {
  const entry = { name: "a", size_bytes: 1 };
  it("never presents a cut listing as complete", () => {
    expect(listingSummary({ entries: [entry], total: 1, truncated: false })).toBe("1 file");
    expect(listingSummary({ entries: [entry], total: 12345, truncated: true })).toBe("First 1 of 12,345 files");
    expect(listingSummary({ entries: [entry, entry], total: 2, truncated: true })).toBe(
      "First 2 files; there are more",
    );
    expect(listingSummary({ entries: [entry, entry], total: null, truncated: true })).toBe(
      "First 2 files; there are more",
    );
  });
});
