// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import path from "node:path";
import {
  defaultRepoRoot,
  formatResolveMessage,
  isTauriDevArgs,
  resolveDevPort,
  spawnLocalBin,
  withTauriDevUrl,
} from "./dev-port.mjs";
import { applySigningIdentity } from "./macos-signing.mjs";
import { stageWaylodeRustcSidecar } from "./waylode-rustc-sidecar.mjs";

const repoRoot = defaultRepoRoot();
const args = process.argv.slice(2);
const env = { ...process.env };

if (process.platform === "darwin") {
  const binDir = path.join(repoRoot, "scripts", "bin");
  env.PATH = env.PATH ? `${binDir}:${env.PATH}` : binDir;
}

const signing = applySigningIdentity({ args, env });
if (signing) console.info(signing);

if (isTauriDevArgs(args)) {
  const result = await resolveDevPort({ repoRoot, env, allowAutoport: true });
  env.GITPULSE_DEV_PORT = String(result.port);
  const notice = formatResolveMessage(result);
  if (notice) console.info(notice);
  args.splice(0, args.length, ...withTauriDevUrl(args, result.port));
}

stageWaylodeRustcSidecar({ repoRoot, args, env });

spawnLocalBin(repoRoot, "tauri", args, env);
