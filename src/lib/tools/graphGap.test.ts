// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { DevmapBuildOutcome } from "../codeintel/types";
import {
  buildGraphIndex,
  classifyGraphGap,
  forgetGraphReading,
  outdatedIndexDirection,
  rebuildLeftItOlder,
  GRAPH_READING_TTL_MS,
  readGraphReading,
  readGraphReadingShared,
} from "./graphGap";

describe("classifyGraphGap", () => {
  it("offers Setup when the graph is missing and the CLI is not installed", () => {
    expect(classifyGraphGap({ graph: "unavailable", devmapInstalled: false })).toBe("cli_missing");
  });

  it("offers Build index when the graph is missing and the CLI is installed", () => {
    expect(classifyGraphGap({ graph: "unavailable", devmapInstalled: true })).toBe("no_index");
  });

  it("does not claim the CLI is missing before the tools status has been read", () => {
    expect(classifyGraphGap({ graph: "unavailable", devmapInstalled: null })).toBe("no_index");
  });

  it("never prompts to install when the graph answers", () => {
    expect(classifyGraphGap({ graph: "available", devmapInstalled: false })).toBe("other");
  });

  it("never prompts to install when the status read itself could not run", () => {
    expect(classifyGraphGap({ graph: "unknown", devmapInstalled: false })).toBe("other");
  });
});

describe("readGraphReading", () => {
  it("reads available and unavailable from the status", async () => {
    expect(await readGraphReading("/r", async () => ({ available: true }))).toBe("available");
    expect(await readGraphReading("/r", async () => ({ available: false }))).toBe("unavailable");
  });

  it("reports a thrown read as unknown, not as unavailable", async () => {
    const read = vi.fn().mockRejectedValue(new Error("ipc down"));
    expect(await readGraphReading("/r", read)).toBe("unknown");
    expect(read).toHaveBeenCalledWith("/r");
  });
});

function outcome(over: Partial<DevmapBuildOutcome>): DevmapBuildOutcome {
  return {
    ok: true,
    binary: "devmap",
    lookup: "path",
    stdout: "",
    stderr: "",
    timed_out: false,
    ...over,
  } as DevmapBuildOutcome;
}

describe("buildGraphIndex", () => {
  it("succeeds when the build does", async () => {
    expect(await buildGraphIndex("/r", async () => outcome({ ok: true }))).toEqual({ ok: true });
  });

  it("returns the CLI's own failure reason", async () => {
    const result = await buildGraphIndex("/r", async () =>
      outcome({ ok: false, stderr: "schema too new" }),
    );
    expect(result).toEqual({ ok: false, error: "schema too new" });
  });

  it("treats a thrown build as a failure", async () => {
    const result = await buildGraphIndex("/r", async () => {
      throw new Error("spawn refused");
    });
    expect(result).toEqual({ ok: false, error: "spawn refused" });
  });
});

describe("readGraphReadingShared", () => {
  it("gives every notice for one repository the same read within the TTL", async () => {
    forgetGraphReading();
    const read = vi.fn(async () => ({ available: false }));
    let t = 1_000;
    const now = () => t;
    const first = await Promise.all([1, 2, 3].map(() => readGraphReadingShared("/r", read, now)));
    expect(first).toEqual(["unavailable", "unavailable", "unavailable"]);
    t += GRAPH_READING_TTL_MS - 1;
    await readGraphReadingShared("/r", read, now);
    expect(read).toHaveBeenCalledTimes(1);
    t += 1;
    await readGraphReadingShared("/r", read, now);
    expect(read).toHaveBeenCalledTimes(2);
    await readGraphReadingShared("/other", read, now);
    expect(read).toHaveBeenCalledTimes(3);
  });

  it("does not keep a read that could not run, and forgets on request", async () => {
    forgetGraphReading();
    const failing = vi.fn(async () => {
      throw new Error("down");
    });
    expect(await readGraphReadingShared("/r", failing)).toBe("unknown");
    await Promise.resolve();
    expect(await readGraphReadingShared("/r", failing)).toBe("unknown");
    expect(failing).toHaveBeenCalledTimes(2);
    const ok = vi.fn(async () => ({ available: false }));
    await readGraphReadingShared("/r", ok);
    forgetGraphReading("/r");
    await readGraphReadingShared("/r", ok);
    expect(ok).toHaveBeenCalledTimes(2);
  });
});

describe("a map in another format", () => {
  const older = { available: false, index_state: "schema_mismatch", recovery_command: "devmap build --manifest" };
  const newer = { available: false, index_state: "schema_mismatch", recovery_command: null };

  it("is told apart from a missing map, by direction", async () => {
    expect(await readGraphReading("/r", async () => older)).toBe("old_format");
    expect(await readGraphReading("/r", async () => newer)).toBe("new_format");
  });

  it("offers a rebuild only for the older one, and only with the CLI installed", () => {
    expect(classifyGraphGap({ graph: "old_format", devmapInstalled: true })).toBe("old_format");
    expect(classifyGraphGap({ graph: "old_format", devmapInstalled: false })).toBe("cli_missing");
    expect(classifyGraphGap({ graph: "new_format", devmapInstalled: true })).toBe("new_format");
    expect(classifyGraphGap({ graph: "new_format", devmapInstalled: false })).toBe("new_format");
  });
});

describe("outdatedIndexDirection", () => {
  it("tells an older index from a newer one, and says nothing for a current one", () => {
    expect(outdatedIndexDirection({ schema_outdated: true, schema_version: 30, expected_schema_version: 45 })).toBe("older");
    expect(outdatedIndexDirection({ schema_outdated: true, schema_version: 47, expected_schema_version: 45 })).toBe("newer");
    expect(outdatedIndexDirection({ schema_outdated: false, schema_version: 45, expected_schema_version: 45 })).toBeNull();
    expect(outdatedIndexDirection(null)).toBeNull();
  });
});

describe("rebuildLeftItOlder", () => {
  const older = { available: false, index_state: "schema_mismatch", recovery_command: "devmap build --manifest" };

  it("is true only when the read after the rebuild still says older", async () => {
    expect(await rebuildLeftItOlder("/r", async () => older)).toBe(true);
    expect(await rebuildLeftItOlder("/r", async () => ({ available: true }))).toBe(false);
    expect(
      await rebuildLeftItOlder("/r", async () => {
        throw new Error("no read");
      }),
    ).toBe(false);
  });
});
