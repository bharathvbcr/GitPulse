#!/usr/bin/env node
/**
 * Verify PINNED_RELEASES in src-tauri/src/tool_install/release.rs against the
 * repository's pinned DEVMAP_REV / MANVI_REV contract and SHA-256 format.
 *
 * When `--verify-downloads` is passed and PINNED_RELEASES is non-empty, each
 * pinned asset is downloaded over HTTPS-only curl and its SHA-256 digest is
 * verified against the pin.
 *
 * Exit: 0 valid · 1 violation · 2 usage / parse error.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const RELEASE_RS = path.join(REPO, "src-tauri", "src", "tool_install", "release.rs");
const RELEASE_YML = path.join(REPO, ".github", "workflows", "release.yml");
const CI_YML = path.join(REPO, ".github", "workflows", "ci.yml");

const VALID_TOOLS = new Set(["devmap", "manvi"]);
const VALID_FORMATS = new Set(["TarGz", "TarXz", "Raw"]);
const VALID_TARGETS = new Set([
  "aarch64-apple-darwin",
  "x86_64-apple-darwin",
  "x86_64-unknown-linux-gnu",
  "aarch64-unknown-linux-gnu",
  "x86_64-pc-windows-msvc",
]);
const REPO_URLS = {
  devmap: "https://github.com/bharathvbcr/DevCouncil",
  manvi: "https://github.com/bharathvbcr/Manvi",
};

function usage() {
  return formatUsage({
    name: "check-pinned-releases",
    summary: "Validate PINNED_RELEASES entries, SHA-256 digests, and workflow revision lockstep.",
    flags: [
      { flag: "--require-pins", description: "Fail if PINNED_RELEASES is empty" },
      { flag: "--verify-downloads", description: "Download each pinned asset over HTTPS and verify SHA-256" },
      { flag: "--json", description: "Machine-readable output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 valid · 1 violation · 2 usage / read error",
  });
}

/**
 * Parse `DEVMAP_REV` and `MANVI_REV` from a workflow YAML string.
 * @param {string} yaml
 */
export function parseWorkflowRevs(yaml) {
  const devmap = /^\s*DEVMAP_REV:\s*([0-9a-f]{40})\b/m.exec(yaml)?.[1] ?? null;
  const manvi = /^\s*MANVI_REV:\s*([0-9a-f]{40})\b/m.exec(yaml)?.[1] ?? null;
  return { devmap, manvi };
}

/**
 * Parse `PINNED_RELEASES` struct literals from `release.rs`.
 * @param {string} rustSource
 */
export function parsePinnedReleases(rustSource) {
  const blockMatch = /pub const PINNED_RELEASES:\s*&\[PinnedRelease\]\s*=\s*&\[([\s\S]*?)\];/.exec(
    rustSource,
  );
  if (!blockMatch) {
    throw new Error("PINNED_RELEASES table not found in release.rs");
  }
  const body = blockMatch[1];
  const entries = [];
  const structRe = /PinnedRelease\s*\{([\s\S]*?)\}/g;
  for (const match of body.matchAll(structRe)) {
    const fields = match[1];
    const readStr = (/** @type {string} */ name) =>
      new RegExp(`${name}\\s*:\\s*"([^"]*)"`).exec(fields)?.[1] ?? null;
    const format = /format\s*:\s*AssetFormat::([A-Za-z0-9_]+)/.exec(fields)?.[1] ?? null;
    entries.push({
      tool: readStr("tool"),
      version: readStr("version"),
      target: readStr("target"),
      asset_name: readStr("asset_name"),
      format,
      sha256: readStr("sha256"),
    });
  }
  return entries;
}

/**
 * Validate parsed pins and workflow revisions.
 * @param {Array<Record<string, string | null>>} pins
 * @param {{ devmap: string | null, manvi: string | null }} releaseRevs
 * @param {{ devmap: string | null, manvi: string | null }} ciRevs
 * @param {{ requirePins?: boolean }} [options]
 */
export function validatePinnedReleases(pins, releaseRevs, ciRevs, options = {}) {
  const errors = [];

  if (!releaseRevs.devmap) errors.push("release.yml is missing DEVMAP_REV");
  if (!releaseRevs.manvi) errors.push("release.yml is missing MANVI_REV");
  if (ciRevs.devmap && releaseRevs.devmap && ciRevs.devmap !== releaseRevs.devmap) {
    errors.push(`DEVMAP_REV mismatch: release.yml (${releaseRevs.devmap}) != ci.yml (${ciRevs.devmap})`);
  }
  if (ciRevs.manvi && releaseRevs.manvi && ciRevs.manvi !== releaseRevs.manvi) {
    errors.push(`MANVI_REV mismatch: release.yml (${releaseRevs.manvi}) != ci.yml (${ciRevs.manvi})`);
  }

  if (options.requirePins && pins.length === 0) {
    errors.push("PINNED_RELEASES is empty (--require-pins)");
  }

  const seen = new Set();
  for (let i = 0; i < pins.length; i += 1) {
    const pin = pins[i];
    const label = `pin[${i}] (${pin.tool ?? "?"}/${pin.target ?? "?"})`;
    if (!pin.tool || !VALID_TOOLS.has(pin.tool)) {
      errors.push(`${label}: invalid tool ${JSON.stringify(pin.tool)}`);
    }
    if (!pin.target || !VALID_TARGETS.has(pin.target)) {
      errors.push(`${label}: invalid target ${JSON.stringify(pin.target)}`);
    }
    if (pin.tool === "manvi" && pin.target?.includes("windows")) {
      errors.push(`${label}: manvi must not ship a Windows prebuilt (syscall::O_NOFOLLOW)`);
    }
    if (!pin.version || !/^v\d+\.\d+\.\d+$/.test(pin.version)) {
      errors.push(`${label}: version must be vMAJOR.MINOR.PATCH (got ${JSON.stringify(pin.version)})`);
    }
    if (!pin.asset_name || (pin.version && !pin.asset_name.includes(pin.version))) {
      errors.push(`${label}: asset_name must contain version ${JSON.stringify(pin.version)}`);
    }
    if (!pin.format || !VALID_FORMATS.has(pin.format)) {
      errors.push(`${label}: invalid AssetFormat ${JSON.stringify(pin.format)}`);
    }
    if (!pin.sha256 || !/^[0-9a-f]{64}$/.test(pin.sha256)) {
      errors.push(`${label}: sha256 must be 64 lowercase hex characters`);
    }
    const key = `${pin.tool}:${pin.target}`;
    if (seen.has(key)) {
      errors.push(`${label}: duplicate (tool, target) pin`);
    }
    seen.add(key);
  }

  return { ok: errors.length === 0, errors };
}

/**
 * Download and verify SHA-256 of each pinned asset via HTTPS-only curl.
 * @param {Array<Record<string, string | null>>} pins
 */
function verifyPinDownloads(pins) {
  /** @type {string[]} */
  const errors = [];
  if (pins.length === 0) return errors;
  const work = mkdtempSync(path.join(tmpdir(), "waylode-pin-verify-"));
  try {
    for (const pin of pins) {
      const repo = REPO_URLS[/** @type {"devmap" | "manvi"} */ (pin.tool)];
      if (!repo || !pin.version || !pin.asset_name || !pin.sha256) continue;
      const url = `${repo}/releases/download/${pin.version}/${pin.asset_name}`;
      const dest = path.join(work, pin.asset_name);
      const res = spawnSync(
        "curl",
        [
          "-q",
          "-fsSL",
          "--proto",
          "=https",
          "--proto-redir",
          "=https",
          "--max-redirs",
          "5",
          "--connect-timeout",
          "10",
          "-o",
          dest,
          url,
        ],
        { encoding: "utf8", timeout: 120_000 },
      );
      if (res.error || res.status !== 0) {
        errors.push(`download failed for ${url}: ${res.stderr?.trim() || res.error?.message || res.status}`);
        continue;
      }
      const actual = createHash("sha256").update(readFileSync(dest)).digest("hex");
      if (actual !== pin.sha256) {
        errors.push(`SHA-256 mismatch for ${pin.asset_name}: expected ${pin.sha256}, got ${actual}`);
      }
    }
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
  return errors;
}

/** @param {string[]} argv */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  const requirePins = argv.includes("--require-pins");
  const verifyDownloads = argv.includes("--verify-downloads");
  const asJson = argv.includes("--json");
  const unknown = argv.find(
    (a) =>
      a !== "--require-pins" &&
      a !== "--verify-downloads" &&
      a !== "--json" &&
      a !== "--help" &&
      a !== "-h",
  );
  if (unknown) {
    console.error(`FAIL: unknown option ${JSON.stringify(unknown)}\n`);
    console.error(usage());
    return 2;
  }

  for (const required of [RELEASE_RS, RELEASE_YML, CI_YML]) {
    if (!existsSync(required)) {
      console.error(`FAIL: missing ${required}`);
      return 2;
    }
  }

  let pins;
  let releaseRevs;
  let ciRevs;
  try {
    pins = parsePinnedReleases(readFileSync(RELEASE_RS, "utf8"));
    releaseRevs = parseWorkflowRevs(readFileSync(RELEASE_YML, "utf8"));
    ciRevs = parseWorkflowRevs(readFileSync(CI_YML, "utf8"));
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (asJson) console.log(JSON.stringify({ ok: false, error: msg }));
    else console.error(`FAIL: ${msg}`);
    return 2;
  }

  const verdict = validatePinnedReleases(pins, releaseRevs, ciRevs, { requirePins });
  if (verdict.ok && verifyDownloads) {
    const dlErrors = verifyPinDownloads(pins);
    if (dlErrors.length > 0) {
      verdict.ok = false;
      verdict.errors.push(...dlErrors);
    }
  }

  if (asJson) {
    console.log(
      JSON.stringify({
        ok: verdict.ok,
        pinCount: pins.length,
        releaseRevs,
        ciRevs,
        errors: verdict.errors,
      }),
    );
  } else if (verdict.ok) {
    if (pins.length === 0) {
      console.log(
        `OK: PINNED_RELEASES is empty (0 pins); DEVMAP_REV=${releaseRevs.devmap?.slice(0, 8)} and MANVI_REV=${releaseRevs.manvi?.slice(0, 8)} match ci.yml`,
      );
    } else {
      console.log(
        `OK: verified ${pins.length} pinned release(s) against DEVMAP_REV=${releaseRevs.devmap?.slice(0, 8)} and MANVI_REV=${releaseRevs.manvi?.slice(0, 8)}`,
      );
    }
  } else {
    for (const err of verdict.errors) {
      console.error(`FAIL: ${err}`);
    }
  }
  return verdict.ok ? 0 : 1;
}

if (
  import.meta.url === `file://${process.argv[1]}` ||
  process.argv[1]?.endsWith("check-pinned-releases.mjs")
) {
  process.exitCode = main();
}
