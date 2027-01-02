// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Keep this process's requests to its own servers off an HTTP proxy.
 *
 * Bun's `fetch` honours `http_proxy` for every host, 127.0.0.1 included, unless
 * `no_proxy` exempts it. Behind a proxy, a probe of a local server would
 * otherwise read the proxy's answer as the server's. Both spellings are set:
 * a `no_proxy` already present wins over a `NO_PROXY` set alone.
 *
 * @param {Record<string, string | undefined>} [env]
 */
export function exemptLoopbackFromProxy(env = process.env) {
  const hosts = (env.no_proxy || env.NO_PROXY || "").split(",").map((host) => host.trim()).filter(Boolean);
  for (const host of ["127.0.0.1", "localhost"]) if (!hosts.includes(host)) hosts.push(host);
  env.no_proxy = env.NO_PROXY = hosts.join(",");
}
