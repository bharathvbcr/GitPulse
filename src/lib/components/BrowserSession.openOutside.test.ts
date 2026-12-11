import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { resolveExternalOpenUrl } from "../browser/browserSession";

describe("BrowserSession openOutside loopback guard", () => {
  it("delegates openOutside to resolveExternalOpenUrl and returns early when !resolved.ok", () => {
    const source = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    const fnStart = source.indexOf("async function openOutside()");
    expect(fnStart).toBeGreaterThan(-1);
    const fnEnd = source.indexOf("\n  }", fnStart);
    const body = source.slice(fnStart, fnEnd);

    const resolveIdx = body.indexOf("resolveExternalOpenUrl(");
    const guardIdx = body.indexOf("if (!resolved.ok)");
    const openIdx = body.indexOf("openExternal(resolved.url)");

    expect(resolveIdx).toBeGreaterThan(-1);
    expect(guardIdx).toBeGreaterThan(resolveIdx);
    expect(openIdx).toBeGreaterThan(guardIdx);
    expect(body).toContain("error = resolved.error;");
    expect(body).toContain("return;");
  });

  it("handles csp_violation events in onPage by surfacing an error banner", () => {
    const source = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    expect(source).toContain('case "csp_violation":');
    expect(source).toContain("event.directive");
    expect(source).toContain("event.blocked_uri");
  });

  it("blocks non-loopback addresses and unwraps gateway URLs to loopback for openOutside", () => {
    expect(resolveExternalOpenUrl("   ")).toBeNull();

    const ext = resolveExternalOpenUrl("https://example.com/");
    expect(ext).toMatchObject({ ok: false });
    if (ext && !ext.ok) {
      expect(ext.error).toContain("Blocked https://example.com/");
    }

    expect(resolveExternalOpenUrl("http://localhost.evil.com/")).toMatchObject({ ok: false });
    expect(resolveExternalOpenUrl("file:///etc/passwd")).toMatchObject({ ok: false });

    expect(resolveExternalOpenUrl("5173/app")).toEqual({
      ok: true,
      url: "http://localhost:5173/app",
    });

    const b64 = Buffer.from("http://localhost:3000", "utf8").toString("base64url");
    expect(
      resolveExternalOpenUrl(`http://127.0.0.1:49152/__waylode_gw/tok123/${b64}/dash`),
    ).toEqual({
      ok: true,
      url: "http://localhost:3000/dash",
    });
  });
});
