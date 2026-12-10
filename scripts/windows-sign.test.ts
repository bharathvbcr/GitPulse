import { describe, expect, it } from "vitest";
import {
  DEFAULT_TIMESTAMP_URL,
  buildSigntoolArgs,
  main,
  resolveSignConfig,
  signWindowsFile,
} from "./windows-sign.mjs";

const VALID_SHA1 = "0123456789abcdef0123456789abcdef01234567";
const FULL_ENV: NodeJS.ProcessEnv = {
  WAYLODE_WINDOWS_SIGN: "1",
  SM_HOST: "https://clientauth.one.digicert.com",
  SM_API_KEY: "test-api-key",
  SM_CLIENT_CERT_FILE: "C:\\runner\\temp\\hsm-client-cert.p12",
  SM_CLIENT_CERT_PASSWORD: "secret",
  WINDOWS_HSM_CERT_SHA1: VALID_SHA1,
  SIGNTOOL_PATH: "C:\\Windows Kits\\10\\bin\\signtool.exe",
};

describe("windows-sign", () => {
  it("skips signing cleanly in local developer builds with no HSM configuration", () => {
    expect(resolveSignConfig({})).toEqual({
      mode: "skip",
      reason: expect.stringContaining("skipping Authenticode signing"),
    });
    const res = signWindowsFile("waylode.exe", { env: {}, exists: () => false });
    expect(res.skipped).toBe(true);
  });

  it("fails closed when signing is required but HSM credentials are missing", () => {
    expect(() => resolveSignConfig({ WAYLODE_WINDOWS_SIGN: "1" })).toThrow(
      /WINDOWS_HSM_CERT_SHA1.*SM_HOST.*SM_API_KEY.*SM_CLIENT_CERT_FILE.*SM_CLIENT_CERT_PASSWORD/,
    );
    expect(() => resolveSignConfig({ SM_HOST: "https://clientauth.one.digicert.com" })).toThrow(
      /WINDOWS_HSM_CERT_SHA1/,
    );
  });

  it("rejects malformed thumbprints and timestamp URLs", () => {
    expect(() =>
      resolveSignConfig({ ...FULL_ENV, WINDOWS_HSM_CERT_SHA1: "not-a-sha1" }),
    ).toThrow(/40-character hexadecimal SHA-1 thumbprint/);
    expect(() =>
      resolveSignConfig({ ...FULL_ENV, WINDOWS_TIMESTAMP_URL: "ftp://bad.example" }),
    ).toThrow(/must be an http\(s\) URL/);
  });

  it("builds RFC 3161 SHA-256 signtool arguments", () => {
    expect(buildSigntoolArgs({ filePath: "Waylode.msi", certSha1: VALID_SHA1 })).toEqual([
      "sign",
      "/v",
      "/fd",
      "sha256",
      "/tr",
      DEFAULT_TIMESTAMP_URL,
      "/td",
      "sha256",
      "/sha1",
      VALID_SHA1,
      "Waylode.msi",
    ]);
  });

  it("invokes signtool with expected arguments and surfaces non-zero exits", () => {
    const calls: Array<{ cmd: string; args: readonly string[] }> = [];
    const okSpawn = ((cmd: string, args: readonly string[]) => {
      calls.push({ cmd, args });
      return { status: 0, stdout: "Successfully signed", stderr: "" };
    }) as unknown as typeof import("node:child_process").spawnSync;

    const result = signWindowsFile("src-tauri\\target\\release\\waylode.exe", {
      env: FULL_ENV,
      spawn: okSpawn,
      exists: () => true,
    });
    expect(result.skipped).toBe(false);
    expect(calls).toHaveLength(1);
    expect(calls[0].cmd).toBe("C:\\Windows Kits\\10\\bin\\signtool.exe");
    expect(calls[0].args).toContain("/tr");
    expect(calls[0].args).toContain(DEFAULT_TIMESTAMP_URL);
    expect(calls[0].args).toContain("/td");
    expect(calls[0].args).toContain("sha256");
    expect(calls[0].args).toContain(VALID_SHA1);

    const failSpawn = (() => ({
      status: 1,
      stdout: "",
      stderr: "SignTool Error: No certificates were found",
    })) as unknown as typeof import("node:child_process").spawnSync;

    expect(() =>
      signWindowsFile("waylode.exe", { env: FULL_ENV, spawn: failSpawn, exists: () => true }),
    ).toThrow(/exited 1.*No certificates were found/s);
  });

  it("answers --help with exit 0 and rejects missing or unknown arguments with exit 2", () => {
    const origLog = console.log;
    const origErr = console.error;
    let out = "";
    console.log = (...args: unknown[]) => {
      out += args.join(" ");
    };
    console.error = () => {};
    try {
      expect(main(["--help"])).toBe(0);
      expect(out).toContain("Usage:");
      expect(main([])).toBe(2);
      expect(main(["--unknown"])).toBe(2);
    } finally {
      console.log = origLog;
      console.error = origErr;
    }
  });
});
