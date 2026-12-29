// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  changedSamples,
  classifyProcessRole,
  createPlatformAdapter,
  discoverMacOSProcesses,
  FB_HEADER_BYTES,
  FB_MAGIC,
  HEIGHT,
  measureMacOSMemory,
  parseArgs,
  parseMacOSProbeOutput,
  RawFramebufferScreen,
  SAME_STATE,
  schedule,
  startupTimes,
  statusDelayMs,
  tiles,
  tilesIn,
  WIDTH,
} from "./bench-head-to-head.mjs";
import { parsePs } from "./native-sample.mjs";

const tempDirs: string[] = [];
afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("bench-head-to-head", () => {
  it("meets a ten-second poll at a different point in each of five rounds", () => {
    const delays = [0, 1, 2, 3, 4].map(statusDelayMs).sort((a, b) => a - b);
    const gaps = delays.map((d, i) => (delays[i + 1] ?? delays[0] + 10_000) - d);
    expect(Math.min(...gaps)).toBeGreaterThanOrEqual(500);
    expect(Math.max(...gaps)).toBeLessThanOrEqual(2_500);
  });

  it("runs every app once a round and gives each a turn at going first", () => {
    const rounds = schedule(["a", "b", "c"], 3);
    for (const round of rounds) expect([...round].sort()).toEqual(["a", "b", "c"]);
    expect(rounds.map((r) => r[0])).toEqual(["a", "b", "c"]);
  });

  const picture = (fill: number, ticks = 0) => Uint32Array.from({ length: 1000 }, (_, i) => (i < ticks ? 9999 : fill));

  it("does not take a still splash screen for a loaded window", () => {
    const states = [
      { at: 300, tiles: picture(1) }, // the splash, unchanged for eight seconds
      { at: 8300, tiles: picture(2) },
      { at: 9000, tiles: picture(3) },
    ];
    expect(startupTimes(states)).toEqual({ firstWindowMs: 300, readyMs: 9000 });
  });

  it("lets a gauge tick after the window is ready", () => {
    const states = [
      { at: 300, tiles: picture(1) },
      { at: 900, tiles: picture(3) },
      { at: 5000, tiles: picture(3, 1000 * SAME_STATE) },
    ];
    expect(startupTimes(states)?.readyMs).toBe(900);
  });

  it("reports an app that drew nothing as no result, not as instant", () => {
    expect(startupTimes([])).toBeNull();
  });

  it("sees one changed sample as one changed tile", () => {
    const a = new Uint32Array(480 * 300).fill(7);
    const b = a.slice();
    b[480 * 100 + 200] = 8;
    expect(changedSamples(tiles(a, 480), tiles(b, 480))).toBe(1);
    expect(tiles(a, 480)).toHaveLength(60 * 38);
  });

  it("picks only the tiles wholly inside a part of the window", () => {
    expect(tilesIn([0, 0, 48, 24])).toEqual([0, 1]);
    expect(tilesIn([10, 24, 62, 24])).toEqual([61, 62]);
    expect(tilesIn([0, 0, 23, 23])).toEqual([]);
  });

  it("counts samples that differ", () => {
    expect(changedSamples(Uint32Array.of(1, 2, 3), Uint32Array.of(1, 5, 6))).toBe(2);
  });

  it("refuses bad arguments", () => {
    const base = ["--config", "c", "--json", "j"];
    expect(parseArgs(base).rounds).toBe(5);
    expect(() => parseArgs(["--json", "j"])).toThrow("required");
    expect(() => parseArgs([...base, "--rounds", "0"])).toThrow("above 0");
    expect(() => parseArgs([...base, "--round", "3"])).toThrow("unknown argument");
    expect(() => parseArgs([...base, "--shots"])).toThrow("requires a value");
  });

  it("parses --wheel-hz and --platform and rejects invalid values", () => {
    const base = ["--config", "c", "--json", "j"];
    expect(parseArgs([...base, "--wheel-hz", "120", "--platform", "macos"])).toMatchObject({
      wheelHz: 120,
      platform: "macos",
    });
    expect(() => parseArgs([...base, "--wheel-hz", "0"])).toThrow("above 0");
    expect(() => parseArgs([...base, "--wheel-hz", "abc"])).toThrow("above 0");
    expect(() => parseArgs([...base, "--platform", "win32"])).toThrow("linux or macos");
  });

  it("samples RawFramebufferScreen into the same tile grid as Xvfb and exports PPM", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "h2h-fb-test-"));
    tempDirs.push(dir);
    const fbPath = path.join(dir, "macos_screen0");
    const w = 24;
    const h = 24;
    const screen = new RawFramebufferScreen(fbPath, w, h);

    // Before the file exists, frame() returns a zeroed grid so startup detection waits cleanly.
    const blank = screen.frame([0, 0, w, h]);
    expect(blank).toHaveLength((w / 3) * (h / 3));
    expect(blank.every((v) => v === 0)).toBe(true);

    const buf = Buffer.alloc(FB_HEADER_BYTES + w * h * 4);
    buf.writeUInt32LE(FB_MAGIC, 0);
    buf.writeUInt32LE(w, 4);
    buf.writeUInt32LE(h, 8);
    buf.writeUInt32LE(0, 12); // seq = 0 -> still blank
    writeFileSync(fbPath, buf);
    expect(changedSamples(blank, screen.frame([0, 0, w, h]))).toBe(0);

    // Paint pixel (3, 6) with RGB (0x12, 0x34, 0x56) -> BGRA little-endian word 0xff123456.
    buf.writeUInt32LE(1, 12); // seq = 1
    buf.writeUInt32LE(0xff123456, FB_HEADER_BYTES + (6 * w + 3) * 4);
    writeFileSync(fbPath, buf);

    const frame = screen.frame([0, 0, w, h]);
    expect(changedSamples(blank, frame)).toBe(1);
    expect(frame[2 * (w / 3) + 1]).toBe(0x123456);
    expect(changedSamples(tiles(blank, w / 3), tiles(frame, w / 3))).toBe(1);

    const ppm = screen.ppm();
    const header = `P6\n${w} ${h}\n255\n`;
    expect(ppm.subarray(0, header.length).toString("ascii")).toBe(header);
    const pxOffset = header.length + (6 * w + 3) * 3;
    expect([ppm[pxOffset], ppm[pxOffset + 1], ppm[pxOffset + 2]]).toEqual([0x12, 0x34, 0x56]);
    screen.close();
  });

  it("classifies host vs WebContent processes and accounts for macOS memory with footprint and RSS fallback", () => {
    expect(classifyProcessRole("/Applications/Waylode.app/Contents/MacOS/waylode")).toBe("host");
    expect(classifyProcessRole("/System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent")).toBe("webcontent");
    expect(classifyProcessRole("/Applications/GitHub Desktop.app/Contents/Frameworks/GitHub Desktop Helper (Renderer).app/Contents/MacOS/GitHub Desktop Helper (Renderer)")).toBe("webcontent");
    expect(classifyProcessRole("/usr/lib/webkit2gtk-4.1/WebKitWebProcess")).toBe("webcontent");

    const rows = parsePs([
      "  100     1  12000  0.1 /System/Library/Frameworks/WebKit.framework/com.apple.WebKit.WebContent", // pre-existing WebKit
      "  500     1  80000  4.2 /Applications/Waylode.app/Contents/MacOS/waylode",
      "  501   500  10000  0.5 /Applications/Waylode.app/Contents/MacOS/waylode-ptyd",
      "  600     1 150000  2.0 /System/Library/Frameworks/WebKit.framework/com.apple.WebKit.WebContent", // launched during run
      "  601     1  25000  0.3 /System/Library/Frameworks/WebKit.framework/com.apple.WebKit.GPU", // launched during run
      "  999     1  40000  0.0 /Applications/Safari.app/Contents/MacOS/Safari",
    ].join("\n"));

    const baselineWebKit = new Set([100]);
    const discovered = discoverMacOSProcesses(rows, 500, baselineWebKit);
    expect(discovered.pids.sort((a, b) => a - b)).toEqual([500, 501, 600, 601]);
    expect(discovered.webContentPids.sort((a, b) => a - b)).toEqual([600, 601]);

    // Footprint reports phys_footprint for 500 and 600; 501 and 601 fall back to ps RSS.
    const footprintByPid: Record<number, number | null> = {
      500: 100 * 1024 * 1024,
      501: null,
      600: 200 * 1024 * 1024,
      601: null,
    };
    const mem = measureMacOSMemory(rows, 500, baselineWebKit, (pid) => footprintByPid[pid] ?? null);
    expect(mem.hostBytes).toBe(100 * 1024 * 1024 + 10_000 * 1024);
    expect(mem.webContentBytes).toBe(200 * 1024 * 1024 + 25_000 * 1024);
    expect(mem.totalBytes).toBe(mem.hostBytes + mem.webContentBytes);
  });

  it("parses macOS probe output and exposes GPU/refresh/wheel metadata via platform adapters", () => {
    const probe = parseMacOSProbeOutput(
      '{"ok":true,"screenRecording":true,"accessibility":true,"displayRefreshHz":120,"gpu":"Apple M3 Max"}\n',
    );
    expect(probe).toEqual({
      ok: true,
      screenRecording: true,
      accessibility: true,
      displayRefreshHz: 120,
      gpu: "Apple M3 Max",
    });

    const macAdapter = createPlatformAdapter("darwin", { probe });
    expect(macAdapter.id).toBe("macos");
    expect(macAdapter.defaultWheelHz).toBeGreaterThan(60);
    expect(macAdapter.hostMetadata(120)).toEqual({
      display: `macOS GPU ${WIDTH}x${HEIGHT} @ 120Hz (Apple M3 Max)`,
      hostExtra: { gpu: "Apple M3 Max", display_refresh_hz: 120 },
      wheelHz: 120,
    });

    const linuxAdapter = createPlatformAdapter("linux");
    expect(linuxAdapter.id).toBe("linux");
    expect(linuxAdapter.hostMetadata(62.5)).toEqual({
      display: `Xvfb ${WIDTH}x${HEIGHT}, software drawing`,
      hostExtra: {},
      wheelHz: 62.5,
    });
    expect(() => createPlatformAdapter("freebsd")).toThrow("unsupported platform");
  });

  it("provides a valid macOS benchmark configuration for all six clients and three pinned repos", () => {
    const configPath = fileURLToPath(new URL("./bench-head-to-head.macos.json", import.meta.url));
    const config = JSON.parse(readFileSync(configPath, "utf8"));
    expect(config.platform).toBe("macos");
    expect(config.wheelHz).toBeGreaterThan(60);
    expect(config.apps.map((a: { id: string }) => a.id)).toEqual([
      "waylode",
      "tower",
      "fork",
      "github-desktop",
      "sublime-merge",
      "lazygit",
    ]);
    for (const app of config.apps) {
      expect(typeof app.licence).toBe("string");
      expect(app.licence.length).toBeGreaterThan(0);
      expect(tilesIn(app.graphRect).length).toBeGreaterThan(0);
      expect(app.scrollAt).toHaveLength(2);
      expect(app.statusRect).toHaveLength(4);
    }
    expect(config.repos.map((r: { id: string }) => r.id)).toEqual(["small", "mono", "linux"]);
  });
});
