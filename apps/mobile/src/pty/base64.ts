/**
 * Binary-safe base64 <-> Uint8Array / UTF-8 codec for mobile PTY frames.
 *
 * Replaces Latin-1 `atob()` decoding so multi-byte UTF-8 sequences (CJK, box-drawing,
 * emoji) and split VT100 escape sequences are decoded losslessly to raw `Uint8Array`
 * bytes before being handed to `terminal.write(bytes)`.
 */

const B64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

const B64_LOOKUP = new Int16Array(128).fill(-1);
for (let i = 0; i < B64_ALPHABET.length; i += 1) {
  B64_LOOKUP[B64_ALPHABET.charCodeAt(i)] = i;
}

/**
 * Decodes standard (or whitespace-padded) base64 into exact raw bytes (`Uint8Array`).
 * Never interprets bytes as Latin-1 characters.
 */
export function decodeBase64ToBytes(b64: string): Uint8Array {
  const clean = b64.replace(/[\r\n\t ]+/g, "");
  if (clean.length === 0) {
    return new Uint8Array(0);
  }
  if (clean.length % 4 === 1) {
    throw new Error("Invalid base64 length.");
  }

  let pad = 0;
  if (clean.endsWith("==")) {
    pad = 2;
  } else if (clean.endsWith("=")) {
    pad = 1;
  }

  const outLen = Math.floor((clean.length * 3) / 4) - pad;
  const out = new Uint8Array(outLen);
  let outIdx = 0;

  for (let i = 0; i < clean.length; i += 4) {
    const c0 = clean.charCodeAt(i);
    const c1 = clean.charCodeAt(i + 1);
    const c2 = i + 2 < clean.length ? clean.charCodeAt(i + 2) : 61; // '='
    const c3 = i + 3 < clean.length ? clean.charCodeAt(i + 3) : 61;

    const v0 = c0 < 128 ? B64_LOOKUP[c0] : -1;
    const v1 = c1 < 128 ? B64_LOOKUP[c1] : -1;
    const v2 = c2 === 61 ? 0 : c2 < 128 ? B64_LOOKUP[c2] : -1;
    const v3 = c3 === 61 ? 0 : c3 < 128 ? B64_LOOKUP[c3] : -1;

    if (v0 < 0 || v1 < 0 || v2 < 0 || v3 < 0) {
      throw new Error("Invalid base64 character.");
    }

    const triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
    if (outIdx < outLen) out[outIdx++] = (triple >> 16) & 0xff;
    if (outIdx < outLen) out[outIdx++] = (triple >> 8) & 0xff;
    if (outIdx < outLen) out[outIdx++] = triple & 0xff;
  }

  return out;
}

/**
 * Encodes arbitrary raw bytes into standard base64 without relying on `Buffer` or `btoa`.
 */
export function encodeBytesToBase64(bytes: Uint8Array): string {
  if (bytes.length === 0) {
    return "";
  }
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i];
    const has1 = i + 1 < bytes.length;
    const has2 = i + 2 < bytes.length;
    const b1 = has1 ? bytes[i + 1] : 0;
    const b2 = has2 ? bytes[i + 2] : 0;

    const triple = (b0 << 16) | (b1 << 8) | b2;
    parts.push(
      B64_ALPHABET[(triple >> 18) & 0x3f],
      B64_ALPHABET[(triple >> 12) & 0x3f],
      has1 ? B64_ALPHABET[(triple >> 6) & 0x3f] : "=",
      has2 ? B64_ALPHABET[triple & 0x3f] : "=",
    );
  }
  return parts.join("");
}

/**
 * Encodes a UTF-8 JavaScript string (including control bytes `0x01..0x1A` and multi-byte
 * Unicode) into standard base64.
 */
export function encodeUtf8ToBase64(input: string): string {
  const bytes = new TextEncoder().encode(input);
  return encodeBytesToBase64(bytes);
}

/**
 * Decodes standard base64 into a UTF-8 string using `TextDecoder` (non-fatal).
 */
export function decodeBase64ToUtf8(b64: string): string {
  return new TextDecoder("utf-8", { fatal: false }).decode(decodeBase64ToBytes(b64));
}
