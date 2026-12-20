// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import http from "node:http";

const port = Number(process.argv[2]);
if (!Number.isInteger(port) || port <= 0) {
  console.error("usage: fixtures/vite/hold-port.mjs <port>");
  process.exit(2);
}

const server = http.createServer(() => {});
server.listen(port, "127.0.0.1", () => {
  process.stdout.write("ready\n");
});
