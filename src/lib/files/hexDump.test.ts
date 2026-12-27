// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  asciiChar,
  bytesFromBase64,
  findBytes,
  hexByte,
  hexOffset,
  inspectBytes,
  parseHexBytes,
  parseOffset,
} from "./hexDump";

const ascii = (text: string) => new TextEncoder().encode(text);

describe("hex rows", () => {
  it("writes offsets, bytes and printable ASCII", () => {
    expect(hexOffset(0x1f0)).toBe("000001F0");
    expect([0x00, 0x41, 0x7f, 0x20, 0xff].map(hexByte)).toEqual(["00", "41", "7F", "20", "FF"]);
    expect([0x00, 0x41, 0x7f, 0x20, 0xff].map(asciiChar).join("")).toBe(".A. .");
  });

  it("decodes the whole file, past the old 16 KiB prefix, and says when it cannot", () => {
    const length = 40_000;
    const bytes = bytesFromBase64(btoa("a".repeat(length - 1) + "z"));
    expect(bytes).toHaveLength(length);
    expect(bytes?.[length - 1]).toBe(0x7a);
    expect(bytesFromBase64("")).toEqual(new Uint8Array());
    expect(bytesFromBase64("!!!!")).toBeNull();
  });
});

describe("parseOffset", () => {
  it("reads hexadecimal, and decimal behind #", () => {
    expect(parseOffset("10", 100)).toBe(16);
    expect(parseOffset(" 0x1F ", 100)).toBe(31);
    expect(parseOffset("#10", 100)).toBe(10);
  });
  it("refuses an offset outside the file or that is not a number", () => {
    for (const value of ["64", "-1", "xyz", "", "#", "1.5"]) expect(parseOffset(value, 100), value).toBeNull();
    expect(parseOffset("63", 100)).toBe(99);
  });
});

describe("byte search", () => {
  it("reads the usual ways of writing bytes and refuses half a byte", () => {
    for (const value of ["DE AD be ef", "deadbeef", "0xDE,0xAD,0xBE,0xEF"]) {
      expect([...parseHexBytes(value)!], value).toEqual([0xde, 0xad, 0xbe, 0xef]);
    }
    for (const value of ["", "abc", "zz", "0x"]) expect(parseHexBytes(value), value).toBeNull();
  });
  it("finds overlapping matches and one at the very end", () => {
    expect(findBytes(ascii("aaa"), ascii("aa")).offsets).toEqual([0, 1]);
    expect(findBytes(ascii("xxab"), ascii("ab")).offsets).toEqual([2]);
    expect(findBytes(ascii("xa"), ascii("ab")).offsets).toEqual([]);
    expect(findBytes(ascii("x"), new Uint8Array()).offsets).toEqual([]);
  });
  it("reports that it stopped at the limit, and only then", () => {
    expect(findBytes(ascii("aaaa"), ascii("a"), 3)).toEqual({ offsets: [0, 1, 2], truncated: true });
    expect(findBytes(ascii("aaa"), ascii("a"), 3).truncated).toBe(false);
  });
});

describe("inspectBytes", () => {
  const value = (bytes: number[], label: string, offset = 0) =>
    inspectBytes(Uint8Array.from(bytes), offset).find((entry) => entry.label === label);

  it("reads both byte orders", () => {
    expect(value([0x01, 0x02], "uint16")).toMatchObject({ little: "513", big: "258" });
    expect(value([0xff, 0xff], "int16")).toMatchObject({ little: "-1", big: "-1" });
    expect(value([0x00, 0x00, 0x80, 0x3f], "float32")?.little).toBe("1");
    expect(value([0x80, 0, 0, 0], "float32")?.big).toBe("-0");
  });
  it("keeps 64-bit integers exact", () => {
    expect(value(Array(8).fill(0xff), "uint64")?.little).toBe("18446744073709551615");
  });
  it("says when the file ends before the value does", () => {
    expect(value([1, 2, 3], "uint32")).toMatchObject({ little: null, big: null });
    expect(value([1, 2, 3], "uint16", 2)).toMatchObject({ little: null });
    expect(value([1, 2, 3], "uint8", 2)?.little).toBe("3");
  });
  it("respects a view into a larger buffer", () => {
    const view = Uint8Array.from([9, 9, 1, 0]).subarray(2);
    expect(inspectBytes(view, 0).find((entry) => entry.label === "uint16")?.little).toBe("1");
  });
});
