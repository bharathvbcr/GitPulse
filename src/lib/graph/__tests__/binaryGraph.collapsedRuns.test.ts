// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import fixture from "./fixtures/binary-graph-parity.fixture.json";
import { decodeCommitGraphBinary } from "../binaryGraph";

/** The header word that holds the length of the JSON at the end of a frame. */
const META_LENGTH_AT = 14 * 4;

/** The Rust-written frame, with `extra` added to the JSON at its end. */
function frame(extra: Record<string, unknown>): Uint8Array {
  const bytes = Uint8Array.from(Buffer.from(fixture.multi_branch.binary_hex, "hex"));
  const length = new DataView(bytes.buffer).getUint32(META_LENGTH_AT, true);
  const start = Buffer.from(bytes).lastIndexOf('{"head_id"');
  const meta: unknown = JSON.parse(Buffer.from(bytes.subarray(start, start + length)).toString());
  const tail = Buffer.from(JSON.stringify(Object.assign({}, meta, extra)));
  const out = new Uint8Array(start + Math.ceil(tail.length / 4) * 4);
  out.set(bytes.subarray(0, start));
  out.set(tail, start);
  new DataView(out.buffer).setUint32(META_LENGTH_AT, tail.length, true);
  return out;
}

describe("collapsed linear runs in a binary frame", () => {
  it("sit on the row they were folded into, and on no other", async () => {
    const plain = await decodeCommitGraphBinary(frame({}));
    expect(plain.rows.map((row) => row.collapsed_run)).toEqual(plain.rows.map(() => undefined));

    const run = { count: 12, start_id: "a".repeat(40), end_id: "b".repeat(40) };
    const { rows } = await decodeCommitGraphBinary(frame({ collapsed_runs: [[1, run]] }));
    expect(rows.length).toBeGreaterThan(2);
    expect(rows.map((row) => row.collapsed_run)).toEqual(rows.map((_row, index) => (index === 1 ? run : undefined)));
    expect(rows.map((row) => row.id)).toEqual(plain.rows.map((row) => row.id));
  });

  it("refuse a row the frame does not have", async () => {
    const { rows } = await decodeCommitGraphBinary(frame({}));
    const run = { count: 2, start_id: "a", end_id: "b" };
    await expect(
      decodeCommitGraphBinary(frame({ collapsed_runs: [[rows.length, run]] })),
    ).rejects.toThrow("out of bounds");
  });
});
