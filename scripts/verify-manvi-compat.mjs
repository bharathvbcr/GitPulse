#!/usr/bin/env node
// Downstream Waylode compatibility check against a candidate `manvi` binary.
//
// Verifies:
//   1. Optional (required for downloaded binaries) SHA-256 digest before execution.
//   2. `manvi version --json` contract (name, platform, go, accepts_credential_fd).
//   3. `manvi use --json` Waylode host contract (additive-only required fields).
//   4. Live `manvi serve` NDJSON ProtocolVersion = 1 calls (`hello`,
//      `policy.check.file`, `policy.check.command` with `scope.allowed_commands`,
//      and error resilience).
//
// Usage:
//   node scripts/verify-manvi-compat.mjs <path-to-manvi-binary> [--sha256 <64-hex>]
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import readline from "node:readline";

const REQUEST_TIMEOUT_MS = Number(process.env.WAYLODE_MANVI_COMPAT_TIMEOUT_MS || "15000");

/**
 * Verifies a file's SHA-256 digest before executing it. Fails closed on any
 * malformed or mismatched digest.
 *
 * @param {string} filePath
 * @param {string} expectedHex
 * @returns {string}
 */
export function verifySha256(filePath, expectedHex) {
  const normalized = String(expectedHex ?? "").trim().toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(normalized)) {
    throw new Error(`expected SHA-256 must be a 64-character hex string, got ${JSON.stringify(expectedHex)}`);
  }
  const actual = createHash("sha256").update(readFileSync(filePath)).digest("hex");
  if (actual !== normalized) {
    throw new Error(`SHA-256 mismatch for ${filePath}: expected ${normalized}, got ${actual}`);
  }
  return actual;
}

/**
 * @param {string} binaryPath
 * @param {string[]} args
 * @param {string} cwd
 */
function runJsonCli(binaryPath, args, cwd) {
  const res = spawnSync(binaryPath, args, {
    cwd,
    encoding: "utf8",
    timeout: REQUEST_TIMEOUT_MS,
    env: { ...process.env, MANVI_HARNESS_INIT_ENABLED: "false" },
  });
  if (res.error) {
    throw new Error(`manvi ${args.join(" ")} failed to spawn: ${res.error.message}`);
  }
  assert.equal(
    res.status,
    0,
    `manvi ${args.join(" ")} exited ${res.status} (stderr: ${(res.stderr || "").trim()})`,
  );
  try {
    return JSON.parse(res.stdout);
  } catch (err) {
    throw new Error(`manvi ${args.join(" ")} emitted invalid JSON: ${res.stdout.trim()} (${err.message})`);
  }
}

/**
 * @param {string} rawLine
 * @param {string | null} expectedId
 */
function assertEnvelope(rawLine, expectedId) {
  let resp;
  try {
    resp = JSON.parse(rawLine);
  } catch (err) {
    throw new Error(`malformed NDJSON response line: ${JSON.stringify(rawLine)} (${err.message})`);
  }
  assert.ok(resp !== null && typeof resp === "object" && !Array.isArray(resp), `response must be an object: ${rawLine}`);
  assert.equal(typeof resp.id, "string", `response.id must be a string: ${rawLine}`);
  if (expectedId !== null) {
    assert.equal(resp.id, expectedId, `response.id mismatch: got ${resp.id}, want ${expectedId}`);
  }
  assert.equal(typeof resp.ok, "boolean", `response.ok must be boolean: ${rawLine}`);
  if (resp.ok) {
    assert.equal(resp.error, undefined, `ok:true response must not carry error: ${rawLine}`);
    assert.notEqual(resp.result, undefined, `ok:true response must carry result: ${rawLine}`);
  } else {
    assert.equal(resp.result, undefined, `ok:false response must not carry result: ${rawLine}`);
    assert.ok(resp.error && typeof resp.error.code === "string" && resp.error.code.length > 0, `missing error.code: ${rawLine}`);
    assert.ok(typeof resp.error.message === "string" && resp.error.message.length > 0, `missing error.message: ${rawLine}`);
  }
  return resp;
}

/**
 * Exercises real `manvi version --json`, `manvi use --json`, and `manvi serve`
 * calls against the candidate binary.
 *
 * @param {string} binaryPath
 * @param {{ expectedSha256?: string }} [opts]
 */
export async function verifyManviBinary(binaryPath, opts = {}) {
  if (opts.expectedSha256 !== undefined && opts.expectedSha256 !== "") {
    verifySha256(binaryPath, opts.expectedSha256);
  }

  const workDir = mkdtempSync(path.join(tmpdir(), "waylode-manvi-compat-"));
  let child;
  let rl;
  try {
    // 1. `manvi version --json`
    const version = runJsonCli(binaryPath, ["version", "--json"], workDir);
    assert.equal(version.name, "manvi", `unexpected version.name: ${JSON.stringify(version.name)}`);
    assert.equal(typeof version.go, "string", "version.go must be a string");
    assert.equal(typeof version.platform, "string", "version.platform must be a string");
    assert.ok(
      typeof version.accepts_credential_fd === "number" && version.accepts_credential_fd >= 1,
      `version.accepts_credential_fd must be >= 1, got ${JSON.stringify(version.accepts_credential_fd)}`,
    );

    // 2. `manvi use --json` (Waylode host contract)
    const useStatus = runJsonCli(binaryPath, ["use", "--json"], workDir);
    for (const field of ["mode", "provider", "provider_from", "model", "model_from"]) {
      assert.equal(typeof useStatus[field], "string", `use --json missing string field ${field}`);
    }
    for (const section of ["local", "cloud", "bedrock"]) {
      assert.ok(
        useStatus[section] !== null && typeof useStatus[section] === "object" && !Array.isArray(useStatus[section]),
        `use --json missing object section ${section}`,
      );
    }

    // 3. `manvi serve` ProtocolVersion = 1 NDJSON contract
    let stderr = "";
    child = spawn(binaryPath, ["serve"], {
      cwd: workDir,
      env: { ...process.env, MANVI_HARNESS_INIT_ENABLED: "false" },
      stdio: ["pipe", "pipe", "pipe"],
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk.toString("utf8");
    });

    rl = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
    const pendingLines = [];
    const waiters = [];
    let closed = false;

    rl.on("line", (line) => {
      if (waiters.length > 0) waiters.shift().resolve(line);
      else pendingLines.push(line);
    });
    rl.on("close", () => {
      closed = true;
      while (waiters.length > 0) {
        waiters.shift().reject(new Error(`manvi serve stdout closed unexpectedly (stderr: ${stderr.trim()})`));
      }
    });

    const exitPromise = new Promise((resolve, reject) => {
      child.on("error", reject);
      child.on("exit", (code, signal) => resolve({ code, signal }));
    });

    const readLine = (label) => {
      if (pendingLines.length > 0) return Promise.resolve(pendingLines.shift());
      if (closed) {
        return Promise.reject(new Error(`manvi serve stdout already closed before ${label} (stderr: ${stderr.trim()})`));
      }
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          const idx = waiters.findIndex((w) => w.resolve === wrappedResolve);
          if (idx >= 0) waiters.splice(idx, 1);
          reject(new Error(`timed out waiting for ${label} after ${REQUEST_TIMEOUT_MS}ms (stderr: ${stderr.trim()})`));
        }, REQUEST_TIMEOUT_MS);
        const wrappedResolve = (line) => {
          clearTimeout(timer);
          resolve(line);
        };
        const wrappedReject = (err) => {
          clearTimeout(timer);
          reject(err);
        };
        waiters.push({ resolve: wrappedResolve, reject: wrappedReject });
      });
    };

    const call = async (id, op, params) => {
      const req = params === undefined ? { id, op } : { id, op, params };
      child.stdin.write(`${JSON.stringify(req)}\n`);
      return assertEnvelope(await readLine(`${op} (${id})`), id);
    };

    const hello = await call("compat-hello", "hello", { protocol: 1, host: "waylode-compat" });
    assert.equal(hello.ok, true, `hello failed: ${JSON.stringify(hello.error)}`);
    assert.equal(hello.result.protocol, 1, "hello.protocol must be 1");
    assert.ok(Array.isArray(hello.result.ops), "hello.ops must be an array");
    for (const op of ["hello", "policy.check.file", "policy.check.command"]) {
      assert.ok(hello.result.ops.includes(op), `hello.ops missing required Waylode op ${op}`);
    }
    assert.ok(hello.result.op_limits && typeof hello.result.op_limits === "object", "hello.op_limits must be an object");

    const fileOk = await call("compat-file-ok", "policy.check.file", {
      root: workDir,
      path: "README.md",
      op: "write",
      scope: { task_id: "compat-1" },
    });
    assert.equal(fileOk.ok, true, `policy.check.file failed: ${JSON.stringify(fileOk.error)}`);
    assert.ok(["allow", "warn", "deny"].includes(fileOk.result.action));

    const fileSecret = await call("compat-file-env", "policy.check.file", {
      root: workDir,
      path: ".env",
      op: "write",
    });
    assert.equal(fileSecret.ok, true);
    assert.equal(fileSecret.result.action, "deny", ".env write must be denied");
    assert.equal(fileSecret.result.severity, "hard");

    // Verify HostScope.allowed_commands is accepted (prevents the silent drop regression).
    const cmdScoped = await call("compat-cmd-scope", "policy.check.command", {
      command: "echo hello",
      root: workDir,
      scope: { task_id: "compat-1", allowed_commands: ["echo *"] },
    });
    assert.equal(cmdScoped.ok, true, `policy.check.command failed: ${JSON.stringify(cmdScoped.error)}`);
    assert.equal(cmdScoped.result.action, "allow", `expected allow for echo hello, got ${JSON.stringify(cmdScoped.result)}`);

    const cmdDeny = await call("compat-cmd-deny", "policy.check.command", {
      command: "git push --force origin main",
      root: workDir,
    });
    assert.equal(cmdDeny.ok, true);
    assert.equal(cmdDeny.result.action, "deny", "force push must be denied");
    assert.equal(cmdDeny.result.severity, "hard");

    const unknown = await call("compat-unknown", "no.such.op", {});
    assert.equal(unknown.ok, false);
    assert.equal(unknown.error.code, "E_BAD_REQUEST");

    child.stdin.end();
    const { code, signal } = await exitPromise;
    assert.equal(signal, null, `manvi serve exited via signal ${signal} (stderr: ${stderr.trim()})`);
    assert.equal(code, 0, `manvi serve exited with code ${code} (stderr: ${stderr.trim()})`);
  } finally {
    rl?.close();
    if (child && !child.killed) child.kill();
    rmSync(workDir, { recursive: true, force: true });
  }
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const args = process.argv.slice(2);
  let binaryPath = "";
  let expectedSha256 = "";
  for (let i = 0; i < args.length; i += 1) {
    if (args[i] === "--sha256") {
      expectedSha256 = args[++i] ?? "";
    } else if (!binaryPath) {
      binaryPath = args[i];
    } else {
      console.error(`unexpected argument: ${args[i]}`);
      process.exit(2);
    }
  }
  if (!binaryPath) {
    console.error("usage: node scripts/verify-manvi-compat.mjs <path-to-manvi-binary> [--sha256 <64-hex>]");
    process.exit(2);
  }
  verifyManviBinary(binaryPath, { expectedSha256 })
    .then(() => {
      console.log("verify-manvi-compat: PASS (version --json, use --json, and serve v1 NDJSON verified)");
    })
    .catch((err) => {
      console.error(`verify-manvi-compat: FAIL: ${err.message}`);
      process.exit(1);
    });
}
