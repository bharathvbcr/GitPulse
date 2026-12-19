#!/usr/bin/env node
/**
 * Check exact Go patch-level version parity across GitPulse's Go modules and
 * any present sibling workspace repositories (DevCouncil, Manvi, Jarvis).
 *
 * Sibling builds fail under GOTOOLCHAIN=local whenever repositories drift by
 * even a single Go patch release. This check compares the `go` directive in
 * `go/go.mod` against:
 *   - plugins/waylode/skills/merge-train/failset/go.mod
 *   - ../DevCouncil/backend/go_orchestrator/go.mod (required with --require-devcouncil)
 *   - ../Manvi/manvi/go.mod (optional when present)
 *   - ../Jarvis/go.mod (optional when present)
 *
 * Usage:
 *   node scripts/check-go-parity.mjs [--require-devcouncil] [--root DIR]
 *
 * Exit codes:
 *   0 all checked go.mod files declare the exact same Go version
 *   1 patch mismatch, malformed go directive, or missing required sibling
 */
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const PATCH_VERSION_RE = /^\d+\.\d+\.\d+$/;

/**
 * Extract the `go` directive version from a go.mod file's text.
 *
 * @param {string} text
 * @param {string} label
 * @returns {string}
 */
export function parseGoDirective(text, label) {
  const match = /^go\s+(\S+)\s*$/m.exec(text);
  if (!match) {
    throw new Error(`${label} declares no go directive`);
  }
  return match[1];
}

/**
 * Compare Go patch versions across GitPulse and sibling workspace repositories.
 *
 * @param {object} [opts]
 * @param {string} [opts.root]
 * @param {boolean} [opts.requireDevCouncil]
 * @param {string} [opts.devcouncilRoot]
 * @param {string} [opts.manviRoot]
 * @param {string} [opts.jarvisRoot]
 * @returns {{ expected: string, checked: Array<{ label: string, file: string, version: string }>, errors: string[] }}
 */
export function checkGoParity({
  root = DEFAULT_ROOT,
  requireDevCouncil = false,
  devcouncilRoot = process.env.GITPULSE_DEVCOUNCIL_ROOT || path.resolve(root, "..", "DevCouncil"),
  manviRoot = process.env.GITPULSE_MANVI_ROOT || path.resolve(root, "..", "Manvi"),
  jarvisRoot = process.env.GITPULSE_JARVIS_ROOT || path.resolve(root, "..", "Jarvis"),
} = {}) {
  const primaryFile = path.join(root, "go", "go.mod");
  if (!existsSync(primaryFile)) {
    return { expected: "", checked: [], errors: [`missing primary module file: ${primaryFile}`] };
  }

  const errors = [];
  let expected;
  try {
    expected = parseGoDirective(readFileSync(primaryFile, "utf8"), "go/go.mod");
  } catch (err) {
    return { expected: "", checked: [], errors: [err instanceof Error ? err.message : String(err)] };
  }

  if (!PATCH_VERSION_RE.test(expected)) {
    errors.push(`go/go.mod declares non-patch Go version ${JSON.stringify(expected)} (expected X.Y.Z)`);
  }

  /** @type {Array<{ label: string, file: string, required: boolean }>} */
  const targets = [
    {
      label: "GitPulse failset",
      file: path.join(root, "plugins", "waylode", "skills", "merge-train", "failset", "go.mod"),
      required: true,
    },
    {
      label: "DevCouncil go_orchestrator",
      file: path.join(devcouncilRoot, "backend", "go_orchestrator", "go.mod"),
      required: requireDevCouncil,
    },
    {
      label: "Manvi",
      file: path.join(manviRoot, "manvi", "go.mod"),
      required: false,
    },
    {
      label: "Jarvis",
      file: path.join(jarvisRoot, "go.mod"),
      required: false,
    },
  ];

  const checked = [{ label: "GitPulse go", file: primaryFile, version: expected }];

  for (const target of targets) {
    if (!existsSync(target.file)) {
      if (target.required) {
        errors.push(`required sibling go.mod missing for ${target.label}: ${target.file}`);
      }
      continue;
    }
    let version;
    try {
      version = parseGoDirective(readFileSync(target.file, "utf8"), target.label);
    } catch (err) {
      errors.push(err instanceof Error ? err.message : String(err));
      continue;
    }
    checked.push({ label: target.label, file: target.file, version });
    if (version !== expected) {
      errors.push(
        `Go version mismatch: GitPulse go/go.mod declares go ${expected}, but ${target.label} (${target.file}) declares go ${version}`,
      );
    }
  }

  return { expected, checked, errors };
}

/**
 * @param {string[]} argv
 */
function main(argv) {
  let requireDevCouncil = false;
  let root = DEFAULT_ROOT;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--require-devcouncil") {
      requireDevCouncil = true;
    } else if (arg === "--root") {
      root = path.resolve(argv[++i] ?? "");
    } else {
      console.error(`check-go-parity: unknown argument: ${arg}`);
      return 1;
    }
  }

  const result = checkGoParity({ root, requireDevCouncil });
  for (const entry of result.checked) {
    console.log(`check-go-parity: ${entry.label} -> go ${entry.version}`);
  }
  if (result.errors.length > 0) {
    for (const error of result.errors) {
      console.error(`ERROR: ${error}`);
    }
    return 1;
  }
  console.log(`check-go-parity: PASS (${result.checked.length} modules aligned on go ${result.expected})`);
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv.slice(2)));
}
