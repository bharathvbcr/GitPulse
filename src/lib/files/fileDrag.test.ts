// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { absoluteIn, FILE_PATHS_TYPE, FILE_PATH_TYPE, readFileDrag, startFileDrag } from "./fileDrag";

function transfer(seed: Record<string, string> = {}) {
  const data = { ...seed };
  return {
    data,
    effectAllowed: "uninitialized",
    get types() {
      return Object.keys(data);
    },
    setData: (type: string, value: string) => void (data[type] = value),
    getData: (type: string) => data[type] ?? "",
  };
}
const asTransfer = (value: ReturnType<typeof transfer>) => value as unknown as DataTransfer;

describe("fileDrag", () => {
  it("joins a row to its checkout with the checkout's own separator", () => {
    expect(absoluteIn("/repo/", "src/a.ts")).toBe("/repo/src/a.ts");
    expect(absoluteIn("C:\\repo", "src/a.ts")).toBe("C:\\repo\\src\\a.ts");
    expect(absoluteIn("/", "a.ts")).toBe("/a.ts");
    expect(absoluteIn("", "a.ts")).toBe("a.ts");
  });

  it("carries every row, and is files only when no row is a folder", () => {
    const registry = { beginInAppDrag: vi.fn() };
    const t = transfer();
    startFileDrag(asTransfer(t), registry, "/repo", [{ path: "a.ts", kind: "file" }, { path: "src", kind: "dir" }]);
    expect(t.data[FILE_PATH_TYPE]).toBe("/repo/a.ts");
    expect(JSON.parse(t.data[FILE_PATHS_TYPE])).toEqual(["/repo/a.ts", "/repo/src"]);
    expect(t.data["text/plain"]).toBe("a.ts\nsrc");
    expect(t.effectAllowed).toBe("copy");
    expect(registry.beginInAppDrag).toHaveBeenCalledWith(["/repo/a.ts", "/repo/src"], false, "files");
  });

  it("lets a dock tab be moved along its strip as well", () => {
    const t = transfer();
    startFileDrag(asTransfer(t), { beginInAppDrag: vi.fn() }, "/repo", [{ path: "a.ts", kind: "file" }], "dock");
    expect(t.effectAllowed).toBe("copyMove");
  });

  it("reads the recorded drag first, then the transfer, and nothing else", () => {
    const none = { currentInAppDrag: () => null };
    const recorded = { currentInAppDrag: () => ({ paths: ["/r/x"], filesOnly: false, origin: "files" as const }) };
    expect(readFileDrag(null, recorded)).toEqual({ paths: ["/r/x"], filesOnly: false });
    expect(readFileDrag(asTransfer(transfer({ [FILE_PATH_TYPE]: "/r/a" })), none)).toEqual({ paths: ["/r/a"], filesOnly: true });
    // Hidden until the drop: a file drag all the same.
    expect(readFileDrag(asTransfer(transfer({ [FILE_PATH_TYPE]: "" })), none)).toEqual({ paths: [], filesOnly: true });
    expect(readFileDrag(asTransfer(transfer({ "text/plain": "/r/a" })), none)).toBeNull();
  });
});
