import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import {
  DEFAULT_TIMESTAMP_URL,
  buildSigntoolSignArgs,
  findSigntool,
  isAzureSigningConfigured,
  isWindowsSigningRequired,
  siblingHelperExecutables,
  signTarget,
} from "./windows-sign.mjs";

const tempDirs: string[] = [];

afterAll(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

function makeFakeRepo(binaries = ["waylode", "wayloded", "waylode-mcp", "waylode-hook", "waylode-ptyd"]) {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-win-sign-"));
  tempDirs.push(dir);
  mkdirSync(path.join(dir, "src-tauri"), { recursive: true });
  writeFileSync(
    path.join(dir, "src-tauri", "tauri.conf.json"),
    JSON.stringify({ mainBinaryName: "waylode" }, null, 2),
  );
  writeFileSync(
    path.join(dir, "src-tauri", "Cargo.toml"),
    binaries.map((name) => `[[bin]]\nname = "${name}"\n`).join("\n"),
  );
  const binDir = path.join(dir, "target", "release");
  mkdirSync(binDir, { recursive: true });
  for (const name of binaries) {
    writeFileSync(path.join(binDir, `${name}.exe`), "MZ");
  }
  const dlib = path.join(dir, "Azure.CodeSigning.Dlib.dll");
  const metadata = path.join(dir, "metadata.json");
  writeFileSync(dlib, "dlib");
  writeFileSync(metadata, "{}");
  return { dir, binDir, dlib, metadata };
}

describe("windows-sign wrapper", () => {
  it("detects Azure Trusted Signing configuration and strict CI requirement", () => {
    expect(isAzureSigningConfigured({})).toBe(false);
    expect(isAzureSigningConfigured({ AZURE_SIGNING_DLIB: "a.dll" })).toBe(false);
    expect(
      isAzureSigningConfigured({ AZURE_SIGNING_DLIB: "a.dll", AZURE_SIGNING_METADATA: "m.json" }),
    ).toBe(true);
    expect(isWindowsSigningRequired({})).toBe(false);
    expect(isWindowsSigningRequired({ WAYLODE_REQUIRE_WINDOWS_SIGNING: "1" })).toBe(true);
  });

  it("skips signing cleanly for local contributor builds when Azure env vars are absent", () => {
    const result = signTarget({
      filePath: "C:\\build\\waylode.exe",
      env: {},
    });
    expect(result).toEqual({ skipped: true, signed: [] });
  });

  it("fails closed in CI when WAYLODE_REQUIRE_WINDOWS_SIGNING=1 and credentials are absent", () => {
    expect(() =>
      signTarget({
        filePath: "C:\\build\\waylode.exe",
        env: { WAYLODE_REQUIRE_WINDOWS_SIGNING: "1" },
      }),
    ).toThrow(/WAYLODE_REQUIRE_WINDOWS_SIGNING=1/);
  });

  it("builds signtool arguments with SHA256 digest, RFC 3161 timestamp, dlib, and metadata", () => {
    expect(
      buildSigntoolSignArgs({
        filePath: "C:\\out\\Waylode.msi",
        dlibPath: "C:\\ts\\Azure.CodeSigning.Dlib.dll",
        metadataPath: "C:\\ts\\metadata.json",
      }),
    ).toEqual([
      "sign",
      "/v",
      "/fd",
      "SHA256",
      "/tr",
      DEFAULT_TIMESTAMP_URL,
      "/td",
      "SHA256",
      "/dlib",
      "C:\\ts\\Azure.CodeSigning.Dlib.dll",
      "/dmdf",
      "C:\\ts\\metadata.json",
      "C:\\out\\Waylode.msi",
    ]);
  });

  it("prefers SIGNTOOL_PATH, then newest matching Windows Kits 10 arch, then PATH fallback", () => {
    expect(findSigntool({ env: { SIGNTOOL_PATH: "D:\\custom\\signtool.exe" } })).toBe("D:\\custom\\signtool.exe");
    const armHit = findSigntool({
      env: {},
      arch: "arm64",
      existsFn: (p) =>
        p === "C:\\Program Files (x86)\\Windows Kits\\10\\bin" ||
        p === "C:\\Program Files (x86)\\Windows Kits\\10\\bin\\10.0.26100.0\\arm64\\signtool.exe",
      readdirFn: () => ["10.0.22621.0", "10.0.26100.0", "x64"],
    });
    expect(armHit).toBe("C:\\Program Files (x86)\\Windows Kits\\10\\bin\\10.0.26100.0\\arm64\\signtool.exe");
    expect(findSigntool({ env: {}, existsFn: () => false })).toBe("signtool.exe");
  });

  it("signs unsigned sibling [[bin]] helpers before waylode.exe and skips already-signed ones", () => {
    const { dir, binDir, dlib, metadata } = makeFakeRepo();
    const mainExe = path.join(binDir, "waylode.exe");
    const calls: Array<{ cmd: string; args: string[] }> = [];

    const result = signTarget({
      filePath: mainExe,
      repoRoot: dir,
      signtool: "signtool.exe",
      env: { AZURE_SIGNING_DLIB: dlib, AZURE_SIGNING_METADATA: metadata },
      sleepMs: () => {},
      runFn: (cmd, args) => {
        calls.push({ cmd, args });
        if (args[0] === "verify") {
          // Pretend wayloded.exe is already signed, others are not.
          return { status: args[3].endsWith("wayloded.exe") ? 0 : 1, stdout: "", stderr: "" };
        }
        return { status: 0, stdout: "Successfully signed", stderr: "" };
      },
    });

    expect(result.skipped).toBe(false);
    expect(result.signed.map((p) => path.basename(p))).toEqual([
      "waylode-mcp.exe",
      "waylode-hook.exe",
      "waylode-ptyd.exe",
      "waylode.exe",
    ]);
    const signCalls = calls.filter((c) => c.args[0] === "sign");
    expect(signCalls).toHaveLength(4);
    expect(signCalls.at(-1)?.args.at(-1)).toBe(mainExe);
  });

  it("does not look for sibling helpers when signing an installer (.msi or -setup.exe)", () => {
    const { dir, binDir } = makeFakeRepo();
    expect(siblingHelperExecutables({ targetPath: path.join(binDir, "Waylode_0.2.0_x64_en-US.msi"), repoRoot: dir })).toEqual([]);
    expect(siblingHelperExecutables({ targetPath: path.join(binDir, "Waylode_0.2.0_x64-setup.exe"), repoRoot: dir })).toEqual([]);
  });

  it("retries transient signtool failures up to maxAttempts and succeeds when a retry passes", () => {
    const { dir, binDir, dlib, metadata } = makeFakeRepo();
    const installer = path.join(binDir, "Waylode_0.2.0_x64_en-US.msi");
    writeFileSync(installer, "msi");
    let attempts = 0;
    const result = signTarget({
      filePath: installer,
      repoRoot: dir,
      signtool: "signtool.exe",
      env: { AZURE_SIGNING_DLIB: dlib, AZURE_SIGNING_METADATA: metadata },
      sleepMs: () => {},
      runFn: () => {
        attempts += 1;
        return attempts < 2
          ? { status: 1, stdout: "", stderr: "timestamp server timeout" }
          : { status: 0, stdout: "ok", stderr: "" };
      },
    });
    expect(attempts).toBe(2);
    expect(result).toEqual({ skipped: false, signed: [installer] });
  });
});
