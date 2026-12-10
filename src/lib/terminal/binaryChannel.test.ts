import { describe, expect, it } from "vitest";
import {
  BINARY_FRAME_HEADER_BYTES,
  createBinaryChannelDrainer,
  unpackBinaryChannelFrames,
} from "./binaryChannel";

function packFrames(
  frames: Array<{ callbackId: number; index: number; bytes: Uint8Array }>,
): ArrayBuffer {
  const total = frames.reduce((sum, f) => sum + BINARY_FRAME_HEADER_BYTES + f.bytes.byteLength, 0);
  const buf = new ArrayBuffer(total);
  const view = new DataView(buf);
  const out = new Uint8Array(buf);
  let offset = 0;
  for (const frame of frames) {
    view.setUint32(offset, frame.callbackId, true);
    view.setUint32(offset + 4, frame.index, true);
    view.setUint32(offset + 8, frame.bytes.byteLength, true);
    offset += BINARY_FRAME_HEADER_BYTES;
    out.set(frame.bytes, offset);
    offset += frame.bytes.byteLength;
  }
  return buf;
}

describe("binaryChannel", () => {
  it("unpacks multiple raw frames preserving callbackId, index, and exact bytes", () => {
    const enc = new TextEncoder();
    const packed = packFrames([
      { callbackId: 10, index: 0, bytes: enc.encode("k") },
      { callbackId: 10, index: 1, bytes: enc.encode("agent burst") },
      { callbackId: 25, index: 0, bytes: new Uint8Array([0x1b, 0x5b, 0x33, 0x31, 0x6d]) },
    ]);

    const unpacked = unpackBinaryChannelFrames(packed);
    expect(unpacked).toHaveLength(3);
    expect(unpacked[0].callbackId).toBe(10);
    expect(unpacked[0].index).toBe(0);
    expect(new TextDecoder().decode(unpacked[0].payload)).toBe("k");
    expect(unpacked[1].callbackId).toBe(10);
    expect(unpacked[1].index).toBe(1);
    expect(new TextDecoder().decode(unpacked[1].payload)).toBe("agent burst");
    expect(unpacked[2].callbackId).toBe(25);
    expect(unpacked[2].index).toBe(0);
    expect(Array.from(new Uint8Array(unpacked[2].payload))).toEqual([0x1b, 0x5b, 0x33, 0x31, 0x6d]);
  });

  it("coalesces concurrent wakeups and drains batches in strict index order", async () => {
    const enc = new TextEncoder();
    const batches: ArrayBuffer[] = [
      packFrames([
        { callbackId: 7, index: 0, bytes: enc.encode("first") },
        { callbackId: 7, index: 1, bytes: enc.encode("second") },
      ]),
      packFrames([{ callbackId: 7, index: 2, bytes: enc.encode("third") }]),
      new ArrayBuffer(0),
    ];

    let fetchCalls = 0;
    const delivered: Array<{ callbackId: number; index: number; text: string }> = [];
    const dec = new TextDecoder();

    const trigger = createBinaryChannelDrainer(
      async () => {
        fetchCalls += 1;
        return batches.shift() ?? new ArrayBuffer(0);
      },
      (callbackId, payload, index) => {
        delivered.push({ callbackId, index, text: dec.decode(payload) });
      },
    );

    // Fire multiple rapid wakeups; drainer must coalesce without interleaving.
    trigger();
    trigger();
    trigger();

    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(delivered).toEqual([
      { callbackId: 7, index: 0, text: "first" },
      { callbackId: 7, index: 1, text: "second" },
      { callbackId: 7, index: 2, text: "third" },
    ]);
    expect(fetchCalls).toBeGreaterThanOrEqual(3);
  });
});
