/**
 * Pure TypeScript helpers for host-rendered VT100 snapshots and per-command
 * signed PTY composer payloads.
 */

const ANSI_16_PALETTE: readonly string[] = [
  "#0f172a", // 0 black
  "#f87171", // 1 red
  "#4ade80", // 2 green
  "#fbbf24", // 3 yellow
  "#60a5fa", // 4 blue
  "#c084fc", // 5 magenta
  "#38bdf8", // 6 cyan
  "#d8e3fb", // 7 white
  "#64748b", // 8 bright black
  "#fca5a5", // 9 bright red
  "#86efac", // 10 bright green
  "#fde047", // 11 bright yellow
  "#93c5fd", // 12 bright blue
  "#d8b4fe", // 13 bright magenta
  "#7dd3fc", // 14 bright cyan
  "#f8fafc", // 15 bright white
];

/**
 * Resolves a host-emitted `PtyStyledSpan` color (`"ansi:N"` or `"#rrggbb"`) to a
 * hex color string suitable for React Native `<Text>` styling.
 */
export function resolveAnsiColor(color: string | undefined): string | undefined {
  if (!color) return undefined;
  if (color.startsWith("#")) return color;
  if (!color.startsWith("ansi:")) return undefined;
  const idx = Number.parseInt(color.slice(5), 10);
  if (!Number.isFinite(idx) || idx < 0 || idx > 255) return undefined;
  if (idx < 16) return ANSI_16_PALETTE[idx];
  if (idx < 232) {
    const n = idx - 16;
    const b = n % 6;
    const g = Math.floor(n / 6) % 6;
    const r = Math.floor(n / 36);
    const toByte = (v: number) => (v === 0 ? 0 : 55 + v * 40);
    return `#${toByte(r).toString(16).padStart(2, "0")}${toByte(g).toString(16).padStart(2, "0")}${toByte(b).toString(16).padStart(2, "0")}`;
  }
  const gray = 8 + (idx - 232) * 10;
  const hex = gray.toString(16).padStart(2, "0");
  return `#${hex}${hex}${hex}`;
}

/**
 * Converts a single ASCII character to its Ctrl control-code byte (`Ctrl-A` = `\x01` .. `Ctrl-Z` = `\x1a`).
 * Returns `null` when `ch` does not map to an ASCII control sequence.
 */
export function applyCtrlModifier(ch: string): string | null {
  if (!ch || ch.length === 0) return null;
  const code = ch.charCodeAt(0);
  if (code >= 0x40 && code <= 0x5f) {
    return String.fromCharCode(code - 0x40);
  }
  if (code >= 0x61 && code <= 0x7a) {
    return String.fromCharCode(code - 0x60);
  }
  return null;
}

/**
 * Builds the exact payload string sent by the command composer, optionally
 * appending a carriage return (`\r`) when `appendEnter` is enabled.
 */
export function buildComposerPayload(text: string, appendEnter: boolean): string {
  if (text.length === 0) {
    return appendEnter ? "\r" : "";
  }
  return appendEnter ? `${text}\r` : text;
}

/**
 * Formats a remaining consent duration in seconds as `"14m 20s left"` or `"42s left"`.
 */
export function formatRemainingConsent(remainingSec: number): string {
  const clamped = Math.max(0, Math.floor(remainingSec));
  const mins = Math.floor(clamped / 60);
  const secs = clamped % 60;
  if (mins > 0) {
    return `${mins}m ${secs}s left`;
  }
  return `${secs}s left`;
}

// Pure-TS SHA-256 fallback (FIPS 180-4) so Hermes/RN without crypto.subtle
// computes byte-identical lowercase hex SHA-256 digests to Rust `sha2::Sha256`.
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function sha256BytesSync(data: Uint8Array): string {
  const bitLenHi = Math.floor((data.length * 8) / 0x100000000);
  const bitLenLo = (data.length * 8) >>> 0;
  const paddedLen = Math.ceil((data.length + 9) / 64) * 64;
  const padded = new Uint8Array(paddedLen);
  padded.set(data);
  padded[data.length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(paddedLen - 8, bitLenHi, false);
  view.setUint32(paddedLen - 4, bitLenLo, false);

  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;

  const w = new Uint32Array(64);
  for (let offset = 0; offset < paddedLen; offset += 64) {
    for (let i = 0; i < 16; i += 1) {
      w[i] = view.getUint32(offset + i * 4, false);
    }
    for (let i = 16; i < 64; i += 1) {
      const w15 = w[i - 15]!;
      const w2 = w[i - 2]!;
      const s0 = ((w15 >>> 7) | (w15 << 25)) ^ ((w15 >>> 18) | (w15 << 14)) ^ (w15 >>> 3);
      const s1 = ((w2 >>> 17) | (w2 << 15)) ^ ((w2 >>> 19) | (w2 << 13)) ^ (w2 >>> 10);
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) >>> 0;
    }

    let a = h0;
    let b = h1;
    let c = h2;
    let d = h3;
    let e = h4;
    let f = h5;
    let g = h6;
    let h = h7;

    for (let i = 0; i < 64; i += 1) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + S1 + ch + SHA256_K[i]! + w[i]!) >>> 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (S0 + maj) >>> 0;

      h = g;
      g = f;
      f = e;
      e = (d + temp1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) >>> 0;
    }

    h0 = (h0 + a) >>> 0;
    h1 = (h1 + b) >>> 0;
    h2 = (h2 + c) >>> 0;
    h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0;
    h5 = (h5 + f) >>> 0;
    h6 = (h6 + g) >>> 0;
    h7 = (h7 + h) >>> 0;
  }

  return [h0, h1, h2, h3, h4, h5, h6, h7]
    .map((x) => x.toString(16).padStart(8, "0"))
    .join("");
}

/**
 * Computes lowercase 64-char hex SHA-256 of UTF-8 encoded `payload`, matching
 * Rust `pty_gate::sha256_hex(payload.as_bytes())`.
 */
export async function sha256HexUtf8(payload: string): Promise<string> {
  const bytes = new TextEncoder().encode(payload);
  const subtle = (
    globalThis as unknown as {
      crypto?: {
        subtle?: { digest(algorithm: string, data: Uint8Array): Promise<ArrayBuffer> };
      };
    }
  ).crypto?.subtle;
  if (subtle) {
    const digest = await subtle.digest("SHA-256", bytes);
    return Array.from(new Uint8Array(digest))
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("");
  }
  return sha256BytesSync(bytes);
}
