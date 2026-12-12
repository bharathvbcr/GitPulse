import { describe, expect, it } from "vitest";
import { WebDriverClient } from "./e2e-driver-smoke.mjs";
import { isAclError, main, openAndSwitchToPopout, parseArgs } from "./e2e-popout-suite.mjs";

describe("e2e-popout-suite", () => {
  it("answers --help with exit 0 and rejects unknown flags with exit 2", async () => {
    const logged: string[] = [];
    const origLog = console.log;
    const origErr = console.error;
    console.log = (...args: unknown[]) => void logged.push(args.join(" "));
    console.error = () => {};
    try {
      expect(await main(["--help"])).toBe(0);
      expect(logged.join("\n")).toContain("Usage:");
      expect(await main(["--bogus"])).toBe(2);
    } finally {
      console.log = origLog;
      console.error = origErr;
    }
  });

  it("validates CLI port and timeout bounds", () => {
    expect(() => parseArgs(["--port", "0"])).toThrow(/1\.\.65535/);
    expect(() => parseArgs(["--timeout", "10"])).toThrow(/30 and 900/);
    const opts = parseArgs(["--port", "4444", "--timeout", "120", "--keep-temp"]);
    expect(opts.port).toBe(4444);
    expect(opts.timeoutSeconds).toBe(120);
    expect(opts.keepTemp).toBe(true);
  });

  it("detects Tauri ACL refusal messages", () => {
    expect(isAclError("Command cmd_get_file_diff not allowed by ACL")).toBe(true);
    expect(isAclError("Permission allow-cmd-foo not found")).toBe(true);
    expect(isAclError("network timeout")).toBe(false);
  });

  it("opens a popout window and switches WebDriver focus to the new window handle", async () => {
    const calls: Array<{ method: string; url: string; body: unknown }> = [];
    let handles = ["win-main"];
    const fakeFetch: typeof fetch = async (input, init) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ method, url, body });

      if (method === "POST" && url.endsWith("/session")) {
        return new Response(JSON.stringify({ value: { sessionId: "sess-pop" } }), { status: 200 });
      }
      if (method === "GET" && url.endsWith("/window/handles")) {
        return new Response(JSON.stringify({ value: handles }), { status: 200 });
      }
      if (method === "POST" && url.endsWith("/execute/async")) {
        handles = ["win-main", "win-diff-1"];
        return new Response(
          JSON.stringify({
            value: {
              ok: true,
              result: {
                opened: true,
                mode: "tauri",
                label: "waylode-popout-diff-1",
                url: "http://tauri.localhost/?popout=diff&repo=%2Ftmp%2Frepo",
              },
            },
          }),
          { status: 200 },
        );
      }
      if (method === "POST" && url.endsWith("/execute/sync")) {
        return new Response(
          JSON.stringify({ value: { href: "http://tauri.localhost/?popout=diff", ready: "complete" } }),
          { status: 200 },
        );
      }
      return new Response(JSON.stringify({ value: null }), { status: 200 });
    };

    const client = new WebDriverClient("http://127.0.0.1:4444", fakeFetch);
    await client.createSession("/bin/waylode");
    const popout = await openAndSwitchToPopout(client, "diff", "/tmp/repo");
    expect(popout).toEqual({
      handle: "win-diff-1",
      label: "waylode-popout-diff-1",
      url: "http://tauri.localhost/?popout=diff&repo=%2Ftmp%2Frepo",
    });

    const switchCall = calls.find((c) => c.method === "POST" && c.url.endsWith("/window"));
    expect(switchCall?.body).toEqual({ handle: "win-diff-1" });
  });
});
