import { describe, expect, it } from "vitest";
import { buildSigntoolPlan } from "./sign-windows.mjs";

describe("sign-windows Authenticode plan", () => {
  it("skips cleanly when no signing credentials are configured and signing is optional", () => {
    const plan = buildSigntoolPlan("C:\\out\\Waylode.exe", {});
    expect(plan).toEqual({ mode: "skip", args: [] });
  });

  it("fails closed when WINDOWS_SIGN_REQUIRED=true and no credentials exist", () => {
    expect(() =>
      buildSigntoolPlan("C:\\out\\Waylode.exe", { WINDOWS_SIGN_REQUIRED: "true" }),
    ).toThrow(/WINDOWS_SIGN_REQUIRED=true/);
  });

  it("builds a SHA-256 + RFC 3161 timestamping PFX plan when WINDOWS_SIGN_PFX_BASE64 is set", () => {
    const plan = buildSigntoolPlan(
      "C:\\out\\Waylode_0.2.0-beta.2_x64-setup.exe",
      {
        WINDOWS_SIGN_PFX_BASE64: "AAAA",
        WINDOWS_SIGN_PFX_PASSWORD: "secret",
        WINDOWS_SIGN_TIMESTAMP_URL: "http://timestamp.digicert.com",
      },
      { pfxPath: "C:\\tmp\\cert.pfx" },
    );
    expect(plan.mode).toBe("pfx");
    expect(plan.args).toEqual([
      "sign",
      "/fd",
      "SHA256",
      "/tr",
      "http://timestamp.digicert.com",
      "/td",
      "SHA256",
      "/f",
      "C:\\tmp\\cert.pfx",
      "/p",
      "secret",
      "C:\\out\\Waylode_0.2.0-beta.2_x64-setup.exe",
    ]);
  });

  it("builds a certificate-store thumbprint plan when WINDOWS_SIGN_THUMBPRINT is set", () => {
    const plan = buildSigntoolPlan("C:\\out\\Waylode.msi", {
      WINDOWS_SIGN_THUMBPRINT: "0123456789ABCDEF",
    });
    expect(plan.mode).toBe("thumbprint");
    expect(plan.args).toContain("/sha1");
    expect(plan.args).toContain("0123456789ABCDEF");
    expect(plan.args.at(-1)).toBe("C:\\out\\Waylode.msi");
  });
});
