#!/usr/bin/env node
/**
 * Extract and validate the embedded RT_MANIFEST (resource type 24) XML from a
 * Windows PE executable (`waylode.exe`).
 *
 * Parses the PE32 / PE32+ resource directory directly in Node.js so it works on
 * Windows x64, Windows ARM64, Linux, and macOS without requiring `mt.exe` on
 * PATH.
 *
 * Exit codes: 0 manifest present and valid · 1 manifest missing or invalid
 * · 2 bad arguments or unreadable binary
 */
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const RT_MANIFEST = 24;
const PE32_MAGIC = 0x10b;
const PE32PLUS_MAGIC = 0x20b;

/**
 * Resolve a Relative Virtual Address (RVA) to a file offset using the PE section table.
 *
 * @param {number} rva
 * @param {{ virtualAddress: number, virtualSize: number, rawSize: number, rawPointer: number }[]} sections
 * @returns {number | null}
 */
function rvaToOffset(rva, sections) {
  for (const section of sections) {
    const span = Math.max(section.virtualSize, section.rawSize);
    if (rva >= section.virtualAddress && rva < section.virtualAddress + span) {
      const delta = rva - section.virtualAddress;
      if (delta < section.rawSize) return section.rawPointer + delta;
    }
  }
  return null;
}

/**
 * Extract all embedded `RT_MANIFEST` (type 24) UTF-8 XML payloads from a PE buffer.
 *
 * @param {Buffer} buf
 * @returns {string[]}
 */
export function extractPeManifests(buf) {
  if (buf.length < 0x40 || buf.readUInt16BE(0) !== 0x4d5a) {
    throw new Error("not a PE executable (missing MZ header)");
  }
  const peOffset = buf.readUInt32LE(0x3c);
  if (peOffset + 24 > buf.length || buf.readUInt32BE(peOffset) !== 0x50450000) {
    throw new Error("not a PE executable (missing PE\\0\\0 signature)");
  }
  const numSections = buf.readUInt16LE(peOffset + 6);
  const optHeaderSize = buf.readUInt16LE(peOffset + 20);
  const optOffset = peOffset + 24;
  if (optOffset + optHeaderSize > buf.length || optHeaderSize < 2) {
    throw new Error("truncated PE optional header");
  }
  const magic = buf.readUInt16LE(optOffset);
  let dataDirOffset;
  let numDataDirs;
  if (magic === PE32_MAGIC) {
    if (optHeaderSize < 96) throw new Error("truncated PE32 optional header");
    numDataDirs = buf.readUInt32LE(optOffset + 92);
    dataDirOffset = optOffset + 96;
  } else if (magic === PE32PLUS_MAGIC) {
    if (optHeaderSize < 112) throw new Error("truncated PE32+ optional header");
    numDataDirs = buf.readUInt32LE(optOffset + 108);
    dataDirOffset = optOffset + 112;
  } else {
    throw new Error(`unsupported PE optional header magic: 0x${magic.toString(16)}`);
  }

  // DataDirectory[2] is the Resource Table.
  if (numDataDirs <= 2 || dataDirOffset + 24 > optOffset + optHeaderSize) {
    return [];
  }
  const rsrcRva = buf.readUInt32LE(dataDirOffset + 16);
  const rsrcSize = buf.readUInt32LE(dataDirOffset + 20);
  if (rsrcRva === 0 || rsrcSize === 0) return [];

  const sectionTableOffset = optOffset + optHeaderSize;
  if (sectionTableOffset + numSections * 40 > buf.length) {
    throw new Error("truncated PE section table");
  }
  /** @type {{ virtualAddress: number, virtualSize: number, rawSize: number, rawPointer: number }[]} */
  const sections = [];
  for (let i = 0; i < numSections; i += 1) {
    const off = sectionTableOffset + i * 40;
    sections.push({
      virtualSize: buf.readUInt32LE(off + 8),
      virtualAddress: buf.readUInt32LE(off + 12),
      rawSize: buf.readUInt32LE(off + 16),
      rawPointer: buf.readUInt32LE(off + 20),
    });
  }

  const rsrcBase = rvaToOffset(rsrcRva, sections);
  if (rsrcBase === null) throw new Error("resource table RVA does not map to any section");

  /**
   * Read directory entries at `dirOffset` (relative to `rsrcBase`).
   * @param {number} dirRel
   * @returns {{ id: number, isSubdir: boolean, offset: number }[]}
   */
  const readDir = (dirRel) => {
    const abs = rsrcBase + dirRel;
    if (abs + 16 > buf.length) throw new Error("truncated PE resource directory");
    const namedCount = buf.readUInt16LE(abs + 12);
    const idCount = buf.readUInt16LE(abs + 14);
    const total = namedCount + idCount;
    if (abs + 16 + total * 8 > buf.length) throw new Error("truncated PE resource directory entries");
    /** @type {{ id: number, isSubdir: boolean, offset: number }[]} */
    const entries = [];
    for (let i = 0; i < total; i += 1) {
      const entryOff = abs + 16 + i * 8;
      const nameOrId = buf.readUInt32LE(entryOff);
      const dataOrSub = buf.readUInt32LE(entryOff + 4);
      entries.push({
        id: nameOrId,
        isSubdir: (dataOrSub & 0x8000_0000) !== 0,
        offset: dataOrSub & 0x7fff_ffff,
      });
    }
    return entries;
  };

  /** @type {string[]} */
  const manifests = [];
  /** @param {number} dirRel @param {number} depth */
  const collectLeaves = (dirRel, depth) => {
    if (depth > 4) throw new Error("PE resource directory exceeds maximum depth");
    for (const entry of readDir(dirRel)) {
      if (entry.isSubdir) {
        collectLeaves(entry.offset, depth + 1);
      } else {
        const dataEntryAbs = rsrcBase + entry.offset;
        if (dataEntryAbs + 16 > buf.length) throw new Error("truncated PE resource data entry");
        const dataRva = buf.readUInt32LE(dataEntryAbs);
        const dataSize = buf.readUInt32LE(dataEntryAbs + 4);
        const dataOff = rvaToOffset(dataRva, sections);
        if (dataOff === null || dataOff + dataSize > buf.length) {
          throw new Error("PE resource data entry points outside file");
        }
        manifests.push(buf.subarray(dataOff, dataOff + dataSize).toString("utf8"));
      }
    }
  };

  for (const typeEntry of readDir(0)) {
    if (typeEntry.id === RT_MANIFEST && typeEntry.isSubdir) {
      collectLeaves(typeEntry.offset, 1);
    }
  }
  return manifests;
}

/**
 * Validate that a Windows manifest XML declares all required Waylode metadata.
 *
 * @param {string} xml
 * @returns {string[]}
 */
export function validateManifestXml(xml) {
  /** @type {string[]} */
  const violations = [];
  if (!/<assembly\b/.test(xml)) violations.push("missing <assembly> root element");
  if (!/<trustInfo\b/.test(xml) || !/<requestedExecutionLevel\b[^>]*\blevel="asInvoker"/.test(xml)) {
    violations.push('missing <trustInfo> with requestedExecutionLevel level="asInvoker"');
  }
  if (!/<supportedOS\b[^>]*\bId="\{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a\}"/i.test(xml)) {
    violations.push("missing Windows 10/11 <supportedOS Id=\"{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}\"/>");
  }
  if (!/<longPathAware\b[^>]*>\s*true\s*<\/longPathAware>/i.test(xml)) {
    violations.push("missing <longPathAware>true</longPathAware>");
  }
  const hasComctlName = /name="Microsoft\.Windows\.Common-Controls"/.test(xml);
  const hasComctlVer = /version="6\.0\.0\.0"/.test(xml);
  if (!hasComctlName || !hasComctlVer) {
    violations.push('missing Microsoft.Windows.Common-Controls version="6.0.0.0" dependency');
  }
  return violations;
}

/**
 * Inspect a PE binary on disk and verify it carries a single valid RT_MANIFEST.
 *
 * @param {string} binaryPath
 * @returns {{ code: number, message: string, violations: string[] }}
 */
export function inspectBinary(binaryPath) {
  if (!existsSync(binaryPath)) {
    return { code: 2, message: `FAIL: binary not found: ${binaryPath}`, violations: [] };
  }
  let manifests;
  try {
    manifests = extractPeManifests(readFileSync(binaryPath));
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    return { code: 2, message: `FAIL: could not parse PE binary ${binaryPath}: ${detail}`, violations: [] };
  }
  if (manifests.length === 0) {
    return { code: 1, message: `FAIL: ${binaryPath} has no embedded RT_MANIFEST resource`, violations: ["missing RT_MANIFEST"] };
  }
  if (manifests.length > 1) {
    return {
      code: 1,
      message: `FAIL: ${binaryPath} has ${manifests.length} embedded RT_MANIFEST resources (expected 1)`,
      violations: ["duplicate RT_MANIFEST"],
    };
  }
  const violations = validateManifestXml(manifests[0]);
  if (violations.length > 0) {
    return {
      code: 1,
      message: `FAIL: ${binaryPath} RT_MANIFEST is incomplete:\n  - ${violations.join("\n  - ")}`,
      violations,
    };
  }
  return {
    code: 0,
    message: `OK: ${binaryPath} embeds a valid RT_MANIFEST (asInvoker, Windows 10/11 supportedOS, longPathAware, Common Controls v6)`,
    violations: [],
  };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  if (wantsHelp(argv)) return { ok: true, help: true, binary: null };
  let binary = null;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--binary") {
      const value = argv[i + 1];
      if (!value || value.startsWith("-")) {
        return { ok: false, error: "--binary requires a path to a Windows PE executable" };
      }
      binary = path.resolve(value);
      i += 1;
    } else {
      return { ok: false, error: `unexpected argument: ${argv[i]}` };
    }
  }
  if (!binary) return { ok: false, error: "--binary <path> is required" };
  return { ok: true, help: false, binary };
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  const parsed = parseArgs(argv);
  if (!parsed.ok) {
    console.error(`check-windows-manifest: ${parsed.error}`);
    return 2;
  }
  if (parsed.help) {
    console.log(
      formatUsage({
        name: "check-windows-manifest",
        summary: "Extract and validate the embedded RT_MANIFEST XML from a Windows PE executable.",
        flags: [{ flag: "--binary <path>", description: "path to the built Windows executable (e.g. waylode.exe)" }],
        exits: "0 valid manifest · 1 missing/invalid manifest · 2 bad args or unreadable PE",
      }),
    );
    return 0;
  }
  const result = inspectBinary(/** @type {string} */ (parsed.binary));
  (result.code === 0 ? console.log : console.error)(result.message);
  return result.code;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
