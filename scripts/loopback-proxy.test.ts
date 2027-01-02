// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawn } from "node:child_process";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { afterEach, expect, it } from "vitest";
import { exemptLoopbackFromProxy } from "./loopback-proxy.mjs";

const servers: Server[] = [];
afterEach(() => {
  for (const server of servers.splice(0)) server.close();
});

async function answering(body: string): Promise<string> {
  const server = createServer((_request, response) => response.end(body));
  servers.push(server);
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
}

it("adds loopback to the exemptions already there, in both spellings, once", () => {
  const env: Record<string, string | undefined> = { no_proxy: "corp.example, localhost", NO_PROXY: "other.example,corp.example" };
  exemptLoopbackFromProxy(env);
  exemptLoopbackFromProxy(env);
  expect(env).toEqual({
    no_proxy: "corp.example,localhost,other.example,127.0.0.1",
    NO_PROXY: "corp.example,localhost,other.example,127.0.0.1",
  });
});

it("reaches a local server directly although a proxy is configured", async () => {
  const [direct, proxy] = [await answering("server"), await answering("proxy")];
  const script =
    `import { exemptLoopbackFromProxy } from ${JSON.stringify(new URL("./loopback-proxy.mjs", import.meta.url).href)};` +
    `exemptLoopbackFromProxy(); console.log(await (await fetch(${JSON.stringify(direct)})).text());`;
  const env = { ...process.env, http_proxy: proxy, HTTP_PROXY: proxy, no_proxy: "", NO_PROXY: "" };
  const child = spawn(process.execPath, ["--input-type=module", "-e", script], { env, stdio: ["ignore", "pipe", "inherit"] });
  let out = "";
  child.stdout.on("data", (chunk) => (out += String(chunk)));
  await new Promise((resolve) => child.on("close", resolve));
  expect(out.trim()).toBe("server");
});
