// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Keep this process's requests to its own servers off an HTTP proxy.
 *
 * Bun's `fetch` honours `http_proxy` for every host, 127.0.0.1 included, unless
 * `no_proxy` exempts it. Behind a proxy, a probe of a local server would
 * otherwise read the proxy's answer as the server's. Both spellings are set:
 * a `no_proxy` already present wins over a `NO_PROXY` set alone. Hosts named in
 * only one of them stay exempt.
 *
 * @param {Record<string, string | undefined>} [env]
 */
export function exemptLoopbackFromProxy(env = process.env) {
  const named = `${env.no_proxy ?? ""},${env.NO_PROXY ?? ""}`.split(",").map((host) => host.trim()).filter(Boolean);
  env.no_proxy = env.NO_PROXY = [...new Set([...named, "127.0.0.1", "localhost"])].join(",");
}
