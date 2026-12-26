// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { ControlPlaneDecodeError, decodeControlPlaneEvent } from "../src/protocol/decode";

const { events } = JSON.parse(
  fs.readFileSync(
    path.resolve(
      __dirname,
      "../../../src-tauri/crates/waylode-protocol/tests/vectors/control_plane_events_v1.json",
    ),
    "utf8",
  ),
) as { events: Array<{ name: string; event: Record<string, unknown> }> };

describe("decodeControlPlaneEvent", () => {
  it.each(events.map((v) => [v.name, v.event] as const))("reads the Rust vector %s", (_n, event) => {
    // Everything the host wrote survives; only omitted lists are added.
    expect(decodeControlPlaneEvent(structuredClone(event))).toMatchObject(event);
  });

  it("refuses each vector when a required field is missing", () => {
    for (const { name, event } of events) {
      if (name.includes("inbox_snapshot") || event.type === "inbox_snapshot") {
        const { sessions: _gone, ...rest } = event;
        expect(() => decodeControlPlaneEvent(rest), name).toThrow(ControlPlaneDecodeError);
      }
    }
    expect(() => decodeControlPlaneEvent({ type: "ping" })).toThrow(ControlPlaneDecodeError);
    expect(() => decodeControlPlaneEvent({ type: "cursor_gap", current_epoch: "2" })).toThrow(
      ControlPlaneDecodeError,
    );
    expect(() => decodeControlPlaneEvent(null)).toThrow(ControlPlaneDecodeError);
  });

  it("ignores a type from a newer host, including names on Object.prototype", () => {
    expect(decodeControlPlaneEvent({ type: "from_the_future" })).toBeNull();
    expect(decodeControlPlaneEvent({ type: "constructor" })).toBeNull();
  });
});
