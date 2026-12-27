// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it } from "vitest";
import {
  binaryPreviewFormat,
  clearRememberedPreviewModes,
  isJsonLines,
  PREVIEW_MODE_STORAGE_KEY,
  previewExtension,
  recalledPreviewMode,
  rememberPreviewMode,
  textPreviewFormat,
} from "./formats";

function memoryStorage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => void values.set(key, value) };
}

beforeEach(clearRememberedPreviewModes);

describe("format by name", () => {
  it("reads the extension, not the folder or a dotfile", () => {
    expect(previewExtension("a/b.d/File.CSV")).toBe("csv");
    expect(previewExtension("a\\x.tar.gz")).toBe("tar.gz");
    expect(previewExtension("dir.csv/readme")).toBe("");
    expect(previewExtension(".json")).toBe("");
  });
  it("sorts files into viewers and leaves the rest alone", () => {
    expect(textPreviewFormat("a.tsv")).toBe("table");
    expect(textPreviewFormat("a.jsonl")).toBe("json");
    expect(textPreviewFormat("a.ipynb")).toBe("notebook");
    expect(binaryPreviewFormat("a.tar.gz")).toBe("archive");
    expect(binaryPreviewFormat("a.woff2")).toBe("font");
    for (const path of ["a.ts", "a", "a.constructor", "a.gz"]) {
      expect(textPreviewFormat(path), path).toBeNull();
      expect(binaryPreviewFormat(path), path).toBeNull();
    }
  });
  it("offers exactly the tables and archives the Rust reader can read", () => {
    const rust = readFileSync(
      fileURLToPath(new URL("../../../../src-tauri/crates/waylode-explorer/src/formats/mod.rs", import.meta.url)),
      "utf8",
    );
    const zips = rust.slice(rust.indexOf("const ZIP_EXTENSIONS"), rust.indexOf("];", rust.indexOf("const ZIP_EXTENSIONS")));
    const named = rust.slice(rust.indexOf("fn format_of"), rust.indexOf("pub fn has_preview"));
    const extensions = [...`${zips}${named}`.matchAll(/"\.([a-z.]+)"/g)].map((match) => match[1]);
    expect(extensions.length).toBeGreaterThan(25);
    for (const ext of extensions) {
      const format = textPreviewFormat(`a.${ext}`) ?? binaryPreviewFormat(`a.${ext}`);
      expect(["table", "notebook", "archive"], ext).toContain(format);
    }
  });
  it("knows which JSON is one value per line", () => {
    expect(isJsonLines("a.ndjson")).toBe(true);
    expect(isJsonLines("a.json")).toBe(false);
  });
});

describe("remembered mode", () => {
  it("is kept per format, across a restart", () => {
    const storage = memoryStorage();
    rememberPreviewMode("table", "source", storage);
    clearRememberedPreviewModes();
    expect(recalledPreviewMode("table", storage)).toBe("source");
    expect(recalledPreviewMode("notebook", storage)).toBe("preview");
    rememberPreviewMode("json", "preview", storage);
    clearRememberedPreviewModes();
    expect(recalledPreviewMode("table", storage)).toBe("source");
    expect(recalledPreviewMode("json", storage)).toBe("preview");
  });
  it("falls back to the default on damaged storage and holds when storage throws", () => {
    for (const raw of ["{", "[]", "null", '{"table":"sideways"}']) {
      expect(recalledPreviewMode("table", memoryStorage({ [PREVIEW_MODE_STORAGE_KEY]: raw })), raw).toBe("preview");
    }
    const refusing = {
      getItem: () => { throw new Error("denied"); },
      setItem: () => { throw new Error("denied"); },
    };
    rememberPreviewMode("table", "source", refusing);
    expect(recalledPreviewMode("table", refusing)).toBe("source");
  });
});
