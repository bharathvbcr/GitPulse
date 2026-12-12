import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { extractPeManifests, inspectBinary, parseArgs, validateManifestXml } from "./check-windows-manifest.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const REAL_MANIFEST = readFileSync(path.join(REPO_ROOT, "src-tauri", "tests.manifest"), "utf8");

/**
 * Build a minimal valid PE32+ image containing `.rsrc` with the given RT_MANIFEST payloads.
 * Supports both x64 (0x8664) and ARM64 (0xaa64) machine headers.
 */
function buildSyntheticPe(manifests: string[], machine = 0x8664): Buffer {
  const peOffset = 0x80;
  const optHeaderSize = 0xf0; // standard PE32+ with 16 data directories
  const sectionTableOffset = peOffset + 24 + optHeaderSize;
  const rsrcFileOffset = 0x200;
  const rsrcRva = 0x2000;

  // Build resource section bytes:
  // Level 1 (Type dir): 1 entry for RT_MANIFEST (24) -> Level 2
  // Level 2 (ID dir): N entries (ID 1..N) -> Level 3 (1 entry each)
  // Level 3 (Lang dir): 1 entry each (lang 1033) -> DataEntry
  const n = manifests.length;
  const chunks: Buffer[] = [];
  let rel = 0;

  const push = (b: Buffer) => {
    const start = rel;
    chunks.push(b);
    rel += b.length;
    return start;
  };

  if (n > 0) {
    const level1 = Buffer.alloc(16 + 8);
    level1.writeUInt16LE(1, 14); // 1 ID entry
    level1.writeUInt32LE(24, 16); // RT_MANIFEST
    const level2Rel = 16 + 8;
    level1.writeUInt32LE((0x8000_0000 | level2Rel) >>> 0, 20);
    push(level1);

    const level2 = Buffer.alloc(16 + n * 8);
    level2.writeUInt16LE(n, 14);
    const level3Start = level2Rel + level2.length;
    for (let i = 0; i < n; i += 1) {
      level2.writeUInt32LE(i + 1, 16 + i * 8);
      level2.writeUInt32LE((0x8000_0000 | (level3Start + i * 24)) >>> 0, 20 + i * 8);
    }
    push(level2);

    const dataEntriesStart = level3Start + n * 24;
    for (let i = 0; i < n; i += 1) {
      const level3 = Buffer.alloc(16 + 8);
      level3.writeUInt16LE(1, 14);
      level3.writeUInt32LE(1033, 16);
      level3.writeUInt32LE(dataEntriesStart + i * 16, 20);
      push(level3);
    }

    const payloadBytes = manifests.map((m) => Buffer.from(m, "utf8"));
    let payloadRel = dataEntriesStart + n * 16;
    for (const payload of payloadBytes) {
      const dataEntry = Buffer.alloc(16);
      dataEntry.writeUInt32LE(rsrcRva + payloadRel, 0);
      dataEntry.writeUInt32LE(payload.length, 4);
      push(dataEntry);
      payloadRel += payload.length;
    }
    for (const payload of payloadBytes) {
      push(payload);
    }
  }

  const rsrcBuf = Buffer.concat(chunks);
  const totalSize = rsrcFileOffset + Math.max(rsrcBuf.length, 0x200);
  const img = Buffer.alloc(totalSize);

  // DOS header
  img.write("MZ", 0, "ascii");
  img.writeUInt32LE(peOffset, 0x3c);

  // PE signature + COFF header
  img.write("PE\0\0", peOffset, "ascii");
  img.writeUInt16LE(machine, peOffset + 4);
  img.writeUInt16LE(1, peOffset + 6); // 1 section
  img.writeUInt16LE(optHeaderSize, peOffset + 20);

  // Optional header (PE32+)
  const optOffset = peOffset + 24;
  img.writeUInt16LE(0x20b, optOffset);
  img.writeUInt32LE(16, optOffset + 108); // NumberOfRvaAndSizes
  if (n > 0) {
    img.writeUInt32LE(rsrcRva, optOffset + 112 + 16); // DataDirectory[2].VirtualAddress
    img.writeUInt32LE(rsrcBuf.length, optOffset + 112 + 20); // DataDirectory[2].Size
  }

  // Section header (.rsrc)
  img.write(".rsrc\0\0\0", sectionTableOffset, "ascii");
  img.writeUInt32LE(rsrcBuf.length, sectionTableOffset + 8);
  img.writeUInt32LE(rsrcRva, sectionTableOffset + 12);
  img.writeUInt32LE(rsrcBuf.length, sectionTableOffset + 16);
  img.writeUInt32LE(rsrcFileOffset, sectionTableOffset + 20);

  rsrcBuf.copy(img, rsrcFileOffset);
  return img;
}

describe("check-windows-manifest", () => {
  it("validates the repository's real src-tauri/tests.manifest XML", () => {
    expect(validateManifestXml(REAL_MANIFEST)).toEqual([]);
  });

  it("extracts and validates RT_MANIFEST from synthetic x64 and ARM64 PE binaries", () => {
    for (const machine of [0x8664, 0xaa64]) {
      const pe = buildSyntheticPe([REAL_MANIFEST], machine);
      const extracted = extractPeManifests(pe);
      expect(extracted).toEqual([REAL_MANIFEST]);

      const dir = mkdtempSync(path.join(tmpdir(), "manifest-check-"));
      try {
        const exe = path.join(dir, "waylode.exe");
        writeFileSync(exe, pe);
        const result = inspectBinary(exe);
        expect(result.code).toBe(0);
        expect(result.violations).toEqual([]);
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
  });

  it("rejects PE binaries with missing, duplicate, or incomplete RT_MANIFEST", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "manifest-fail-"));
    try {
      const missing = path.join(dir, "missing.exe");
      writeFileSync(missing, buildSyntheticPe([]));
      expect(inspectBinary(missing).code).toBe(1);

      const dup = path.join(dir, "dup.exe");
      writeFileSync(dup, buildSyntheticPe([REAL_MANIFEST, REAL_MANIFEST]));
      expect(inspectBinary(dup).code).toBe(1);

      const minimal = path.join(dir, "minimal.exe");
      writeFileSync(
        minimal,
        buildSyntheticPe([
          '<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0"></assembly>',
        ]),
      );
      const res = inspectBinary(minimal);
      expect(res.code).toBe(1);
      expect(res.violations).toHaveLength(4);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("parses CLI flags strictly", () => {
    expect(parseArgs(["--binary", "/tmp/waylode.exe"])).toEqual({
      ok: true,
      help: false,
      binary: path.resolve("/tmp/waylode.exe"),
    });
    expect(parseArgs(["--help"])).toEqual({ ok: true, help: true, binary: null });
    expect(parseArgs([])).toMatchObject({ ok: false });
    expect(parseArgs(["--binary"])).toMatchObject({ ok: false });
  });
});
