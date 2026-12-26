// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The whole file's bytes, or null when the text is not base64. */
export function bytesFromBase64(base64: string): Uint8Array<ArrayBuffer> | null {
  if (typeof atob !== "function") return null;
  try {
    const binary = atob(base64);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
    return bytes;
  } catch {
    return null;
  }
}

export const HEX_ROW_BYTES = 16;

export function hexOffset(offset: number): string {
  return offset.toString(16).padStart(8, "0").toUpperCase();
}

export function hexByte(byte: number): string {
  return byte.toString(16).padStart(2, "0").toUpperCase();
}

export function asciiChar(byte: number): string {
  return byte >= 32 && byte <= 126 ? String.fromCharCode(byte) : ".";
}

/**
 * The offset a jump field asks for, or null. Hexadecimal, as the offset column
 * is, with or without `0x`; `#` in front reads it as decimal.
 */
export function parseOffset(value: string, length: number): number | null {
  const text = value.trim();
  const decimal = /^#(\d+)$/.exec(text);
  const hex = /^(?:0x)?([0-9a-f]+)$/i.exec(text);
  const offset = decimal ? Number(decimal[1]) : hex ? Number.parseInt(hex[1], 16) : NaN;
  return Number.isSafeInteger(offset) && offset < length ? offset : null;
}

/** `DE AD be ef`, `deadbeef` or `0xDE,0xAD` as bytes; null for anything else. */
export function parseHexBytes(value: string): Uint8Array | null {
  const digits = value.replace(/0x/gi, "").replace(/[\s,]+/g, "");
  if (!digits || digits.length % 2 !== 0 || !/^[0-9a-f]+$/i.test(digits)) return null;
  return Uint8Array.from({ length: digits.length / 2 }, (_, i) =>
    Number.parseInt(digits.slice(i * 2, i * 2 + 2), 16),
  );
}

export const MAX_BYTE_MATCHES = 10_000;

/** Every start of `needle`, overlaps included; `truncated` when there are more than `limit`. */
export function findBytes(
  bytes: Uint8Array,
  needle: Uint8Array,
  limit = MAX_BYTE_MATCHES,
): { offsets: number[]; truncated: boolean } {
  const offsets: number[] = [];
  if (!needle.length) return { offsets, truncated: false };
  const last = bytes.length - needle.length;
  for (let at = bytes.indexOf(needle[0]); at !== -1 && at <= last; at = bytes.indexOf(needle[0], at + 1)) {
    let i = 1;
    while (i < needle.length && bytes[at + i] === needle[i]) i += 1;
    if (i < needle.length) continue;
    if (offsets.length === limit) return { offsets, truncated: true };
    offsets.push(at);
  }
  return { offsets, truncated: false };
}

export interface InspectedValue {
  label: string;
  /** Null when the file ends before the value does. */
  little: string | null;
  big: string | null;
}

/** The byte at `offset` and what follows it, read as each number type in both byte orders. */
export function inspectBytes(bytes: Uint8Array, offset: number): InspectedValue[] {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const read = (label: string, size: number, get: (little: boolean) => number | bigint): InspectedValue => {
    if (offset < 0 || offset + size > bytes.length) return { label, little: null, big: null };
    // Object.is keeps the sign of a negative zero, which String() drops.
    const text = (little: boolean) => {
      const value = get(little);
      return Object.is(value, -0) ? "-0" : String(value);
    };
    return { label, little: text(true), big: text(false) };
  };
  return [
    read("int8", 1, () => view.getInt8(offset)),
    read("uint8", 1, () => view.getUint8(offset)),
    read("int16", 2, (le) => view.getInt16(offset, le)),
    read("uint16", 2, (le) => view.getUint16(offset, le)),
    read("int32", 4, (le) => view.getInt32(offset, le)),
    read("uint32", 4, (le) => view.getUint32(offset, le)),
    read("int64", 8, (le) => view.getBigInt64(offset, le)),
    read("uint64", 8, (le) => view.getBigUint64(offset, le)),
    read("float32", 4, (le) => view.getFloat32(offset, le)),
    read("float64", 8, (le) => view.getFloat64(offset, le)),
  ];
}
