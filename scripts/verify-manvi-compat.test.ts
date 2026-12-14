import { createHash } from "node:crypto";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { verifyManviBinary, verifySha256 } from "./verify-manvi-compat.mjs";

const dirs: string[] = [];
afterEach(() => {
  while (dirs.length > 0) rmSync(dirs.pop()!, { recursive: true, force: true });
});

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

describe("verify-manvi-compat", () => {
  it("accepts a matching SHA-256 and fails closed on mismatch or malformed digest", () => {
    const dir = makeTempDir("waylode-sha-");
    const file = path.join(dir, "manvi");
    writeFileSync(file, "candidate-binary-bytes");
    const digest = createHash("sha256").update("candidate-binary-bytes").digest("hex");

    expect(verifySha256(file, digest)).toBe(digest);
    expect(verifySha256(file, digest.toUpperCase())).toBe(digest);
    expect(() => verifySha256(file, "0".repeat(64))).toThrow(/SHA-256 mismatch/);
    expect(() => verifySha256(file, "not-a-digest")).toThrow(/64-character hex/);
    expect(() => verifySha256(file, "")).toThrow(/64-character hex/);
  });

  it.skipIf(process.platform === "win32")(
    "exercises version --json, use --json, and serve NDJSON against a stub binary",
    async () => {
      const dir = makeTempDir("waylode-stub-manvi-");
      const bin = path.join(dir, "manvi");
      const script = `#!/usr/bin/env node
const readline = require("node:readline");
const args = process.argv.slice(2);
if (args[0] === "version" && args[1] === "--json") {
  console.log(JSON.stringify({
    name: "manvi",
    version: "v0.9.9",
    go: "go1.27.4",
    platform: "linux/amd64",
    accepts_credential_fd: 1,
  }));
  process.exit(0);
}
if (args[0] === "use" && args[1] === "--json") {
  console.log(JSON.stringify({
    mode: "cloud",
    provider: "anthropic",
    provider_from: "default",
    user_config: "",
    shadowed_by: [],
    model: "claude-sonnet-4-6",
    model_from: "default",
    local: { base_url: "", base_url_from: "" },
    cloud: { key_present: false },
    bedrock: { region: "" },
    warnings: [],
  }));
  process.exit(0);
}
if (args[0] === "serve") {
  const rl = readline.createInterface({ input: process.stdin });
  rl.on("line", (line) => {
    const req = JSON.parse(line);
    if (req.op === "hello") {
      console.log(JSON.stringify({
        id: req.id,
        ok: true,
        result: { protocol: 1, ops: ["hello", "policy.check.file", "policy.check.command"], posture: "host", op_limits: {} },
      }));
    } else if (req.op === "policy.check.file") {
      const deny = req.params?.path === ".env";
      console.log(JSON.stringify({
        id: req.id,
        ok: true,
        result: { action: deny ? "deny" : "allow", rule: deny ? "secret.env" : "", severity: deny ? "hard" : "none" },
      }));
    } else if (req.op === "policy.check.command") {
      const deny = String(req.params?.command || "").includes("--force");
      console.log(JSON.stringify({
        id: req.id,
        ok: true,
        result: { action: deny ? "deny" : "allow", rule: deny ? "git.force_push" : "", severity: deny ? "hard" : "none" },
      }));
    } else {
      console.log(JSON.stringify({
        id: req.id,
        ok: false,
        error: { code: "E_BAD_REQUEST", message: "unknown op" },
      }));
    }
  });
  return;
}
process.exit(2);
`;
      writeFileSync(bin, script);
      chmodSync(bin, 0o755);
      const digest = createHash("sha256").update(script).digest("hex");

      await expect(verifyManviBinary(bin, { expectedSha256: digest })).resolves.toBeUndefined();
      await expect(verifyManviBinary(bin, { expectedSha256: "f".repeat(64) })).rejects.toThrow(/SHA-256 mismatch/);
    },
  );
});
