// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  chunkMayHoldUrlScheme,
  extractLoopbackServerUrl,
  scanChunkForServerUrl,
  SERVER_URL_SCAN_MAX_BYTES,
} from "./commandBlocks";

const enc = new TextEncoder();
const open = { browserSessions: true, onscreen: true, devServerUrl: null };

/** A decoder that counts the work it is given. */
function countingDecoder() {
  const real = new TextDecoder();
  const calls: number[] = [];
  const decoder = {
    decode(input?: BufferSource, options?: TextDecodeOptions) {
      calls.push((input as Uint8Array).length);
      return real.decode(input, options);
    },
  } as TextDecoder;
  return { decoder, calls };
}

describe("the byte pre-gate", () => {
  it("passes only a chunk holding ://", () => {
    expect(chunkMayHoldUrlScheme(enc.encode("plain build output\r\n"))).toBe(false);
    expect(chunkMayHoldUrlScheme(enc.encode("\x1b[32mdone\x1b[0m: 12 files / 3 dirs"))).toBe(false);
    expect(chunkMayHoldUrlScheme(enc.encode("Local: http://localhost:5173/"))).toBe(true);
    expect(chunkMayHoldUrlScheme(enc.encode("a:/b"))).toBe(false);
    expect(chunkMayHoldUrlScheme(enc.encode("x://"))).toBe(true);
    expect(chunkMayHoldUrlScheme(enc.encode("trailing:"))).toBe(false);
    expect(chunkMayHoldUrlScheme(new Uint8Array(0))).toBe(false);
  });
});

describe("scanChunkForServerUrl", () => {
  it("decodes nothing for a chunk with no ://, however much escape output it carries", () => {
    const { decoder, calls } = countingDecoder();
    const chunk = enc.encode("\x1b[1;32m✔\x1b[0m compiled in 12ms\r\n".repeat(100));
    expect(scanChunkForServerUrl(chunk, open, decoder)).toBeNull();
    expect(calls).toEqual([]);
  });

  it("finds what extractLoopbackServerUrl finds in the cases it already pins", () => {
    const { decoder } = countingDecoder();
    for (const text of [
      "\x1b[32m  ➜  Local:   \x1b[36mhttp://localhost:\x1b[1m5173\x1b[22m/\x1b[0m\r\n",
      "Listening on http://0.0.0.0:3000/app.",
      "Fetched https://api.github.com:443/repos",
      "Invalid port http://localhost:99999/",
    ]) {
      expect(scanChunkForServerUrl(enc.encode(text), open, decoder)).toBe(extractLoopbackServerUrl(text));
    }
    expect(scanChunkForServerUrl(enc.encode("ready http://127.0.0.1:8080/app"), open, decoder)).toBe(
      "http://127.0.0.1:8080/app",
    );
  });

  it("does not look once a URL is known, while the pane is off screen, or without browser sessions", () => {
    const { decoder, calls } = countingDecoder();
    const chunk = enc.encode("Local: http://localhost:5173/");
    expect(scanChunkForServerUrl(chunk, { ...open, devServerUrl: "http://localhost:3000/" }, decoder)).toBeNull();
    expect(scanChunkForServerUrl(chunk, { ...open, onscreen: false }, decoder)).toBeNull();
    expect(scanChunkForServerUrl(chunk, { ...open, browserSessions: false }, decoder)).toBeNull();
    expect(calls).toEqual([]);
  });

  it("skips bulk chunks", () => {
    const { decoder, calls } = countingDecoder();
    const big = enc.encode("http://localhost:5173/ " + "x".repeat(SERVER_URL_SCAN_MAX_BYTES));
    expect(scanChunkForServerUrl(big, open, decoder)).toBeNull();
    expect(calls).toEqual([]);
  });

  it("carries no decoder state between chunks: a skipped chunk cannot splice onto the next", () => {
    const decoder = new TextDecoder();
    // "✔" is E2 9C 94. A chunk ending mid-character, then one that starts with
    // the rest of it and a URL: the URL must still come out clean.
    const euro = enc.encode("✔");
    const head = Uint8Array.of(...enc.encode("ok "), euro[0], euro[1]);
    const tail = Uint8Array.of(euro[2], ...enc.encode(" http://localhost:4000/"));
    expect(scanChunkForServerUrl(head, open, decoder)).toBeNull();
    expect(scanChunkForServerUrl(tail, open, decoder)).toBe("http://localhost:4000/");
  });
});

describe("the output hook in TerminalSession.svelte", () => {
  const source = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalSession.svelte"),
    "utf8",
  );
  it("goes through the gated scan and never streams every chunk through a decoder", () => {
    expect(source).toContain("scanChunkForServerUrl(");
    expect(source).not.toContain("outputTextDecoder.decode(bytes, { stream: true })");
    expect(source).not.toMatch(/extractLoopbackServerUrl\(decoded\)/);
  });
});
