import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { isLoopbackUrl, normalizeAddress, unwrapGatewayUrl } from "../browser/browserSession";

describe("BrowserSession openOutside loopback guard", () => {
  it("guards openOutside with unwrapGatewayUrl and isLoopbackUrl before calling openExternal", () => {
    const source = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    const fnStart = source.indexOf("async function openOutside()");
    expect(fnStart).toBeGreaterThan(-1);
    const fnEnd = source.indexOf("\n  }", fnStart);
    const body = source.slice(fnStart, fnEnd);

    const unwrapIdx = body.indexOf("unwrapGatewayUrl(");
    const checkIdx = body.indexOf("isLoopbackUrl(");
    const openIdx = body.indexOf("openExternal(");

    expect(unwrapIdx).toBeGreaterThan(-1);
    expect(checkIdx).toBeGreaterThan(unwrapIdx);
    expect(openIdx).toBeGreaterThan(checkIdx);
    expect(body).toContain("error =");
    expect(body).toContain("return;");
  });

  it("handles csp_violation events in onPage by surfacing an error banner", () => {
    const source = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    expect(source).toContain('case "csp_violation":');
    expect(source).toContain("event.directive");
    expect(source).toContain("event.blocked_uri");
  });

  it("blocks non-loopback addresses and unwraps gateway URLs to loopback for openOutside", () => {
    const resolveForOutside = (address: string) => {
      const normalized = normalizeAddress(address);
      const url = unwrapGatewayUrl(normalized);
      return { url, allowed: isLoopbackUrl(url) };
    };

    expect(resolveForOutside("https://example.com/")).toEqual({
      url: "https://example.com/",
      allowed: false,
    });
    expect(resolveForOutside("http://localhost.evil.com/")).toEqual({
      url: "http://localhost.evil.com/",
      allowed: false,
    });
    expect(resolveForOutside("file:///etc/passwd")).toEqual({
      url: "file:///etc/passwd",
      allowed: false,
    });
    expect(resolveForOutside("5173/app")).toEqual({
      url: "http://localhost:5173/app",
      allowed: true,
    });

    const b64 = Buffer.from("http://localhost:3000", "utf8").toString("base64url");
    expect(resolveForOutside(`http://127.0.0.1:49152/__waylode_gw/tok123/${b64}/dash`)).toEqual({
      url: "http://localhost:3000/dash",
      allowed: true,
    });
  });
});
