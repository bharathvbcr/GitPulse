// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Runs the PowerShell commands the policy console shows on Windows. An
 * administrator pastes them, so what they leave behind when a step fails matters
 * as much as a clean install.
 */

import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runInNewContext } from "node:vm";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

const WINDOWS = process.platform === "win32";
const SOURCE = "policy-1.json";
const TIMEOUT = 60_000;

const run = (shell: string, script: string, cwd: string) =>
  spawnSync(shell, ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", script], {
    cwd,
    encoding: "utf8",
    timeout: TIMEOUT,
  });

/** Windows PowerShell 5.1 comes with Windows; `pwsh` is the one on other systems. */
const shells = (WINDOWS ? ["powershell", "pwsh"] : ["pwsh"]).filter(
  (shell) => spawnSync(shell, ["-NoProfile", "-Command", "exit 0"], { timeout: TIMEOUT }).status === 0,
);

/** The commands for `path`, without the `wl policy status` that follows them. */
function commands(path: string): string {
  const page = readFileSync(
    join(import.meta.dirname, "../src-tauri/src/enterprise_console/console.js"),
    "utf8",
  ).replaceAll("\r\n", "\n");
  // Up to the next function: the commands have a "}" line of their own.
  const source = /^function windowsInstall\(path\) \{[\s\S]*?^\}(?=\n\nfunction )/m.exec(page)?.[0];
  if (!source) throw new Error("console.js has no windowsInstall");
  const text = runInNewContext(`${source}; windowsInstall(path)`, { path, fileName: SOURCE });
  const [block, status] = String(text).split(/\n(?=wl policy status$)/);
  expect(status).toBe("wl policy status");
  return block;
}

it.runIf(WINDOWS)("finds the PowerShell that comes with Windows", () => {
  expect(shells).toContain("powershell");
});

describe.each(shells)("the Windows install commands in %s", (shell) => {
  let root: string;
  let downloads: string;
  let managed: string;
  let installed: string;

  beforeEach(() => {
    root = realpathSync.native(mkdtempSync(join(tmpdir(), "waylode-install-")));
    downloads = join(root, "downloads");
    managed = join(root, "Waylode", "managed");
    installed = join(managed, "policy.json");
    mkdirSync(downloads);
  });
  afterEach(() => rmSync(root, { recursive: true, force: true }));

  /** `icacls` is replaced by a function unless `real`; it fails on `failOn`. */
  function install({ failOn = "", real = false, after = "" } = {}) {
    // The page joins with "\", which is part of a name on other systems.
    const text = commands("R:\\Waylode\\managed\\policy.json").replaceAll(
      /'R:\\([^']*)'/g,
      (_, path: string) => `'${join(root, ...path.split("\\"))}'`,
    );
    const stub = `function icacls { $global:LASTEXITCODE = [int]('${failOn}' -and "$args" -like '*${failOn}*') }\n`;
    const script = join(root, "install.ps1");
    writeFileSync(script, `${real ? "" : stub}${text}\n${after}`);
    return run(shell, script, downloads);
  }

  const old = () => {
    mkdirSync(managed, { recursive: true });
    writeFileSync(installed, "old");
  };
  const download = () => writeFileSync(join(downloads, SOURCE), "new");

  it("installs, and replaces an installed policy", { timeout: TIMEOUT }, () => {
    download();
    expect(install()).toMatchObject({ status: 0 });
    expect(readFileSync(installed, "utf8")).toBe("new");
    writeFileSync(installed, "old");
    expect(install()).toMatchObject({ status: 0 });
    expect(readFileSync(installed, "utf8")).toBe("new");
    expect(readdirSync(managed)).toEqual(["policy.json"]);
  });

  it("keeps the installed policy when the new file is not in this folder", { timeout: TIMEOUT }, () => {
    old();
    expect(install().status).not.toBe(0);
    expect(readFileSync(installed, "utf8")).toBe("old");
  });

  it("changes nothing on a new machine without the file", { timeout: TIMEOUT }, () => {
    expect(install().status).not.toBe(0);
    expect(existsSync(join(root, "Waylode"))).toBe(false);
  });

  it("keeps the installed policy when the access of the new one cannot be set", { timeout: TIMEOUT }, () => {
    old();
    download();
    expect(install({ failOn: "/reset" }).status).not.toBe(0);
    expect(readFileSync(installed, "utf8")).toBe("old");
  });

  it("refuses a folder that is a link", { timeout: TIMEOUT }, () => {
    download();
    const elsewhere = join(root, "elsewhere");
    mkdirSync(elsewhere);
    symlinkSync(elsewhere, join(root, "Waylode"), "junction");
    const result = install();
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain("is a link");
    expect(readdirSync(elsewhere)).toEqual([]);
  });

  // Only an administrator can give a file to Administrators.
  const elevated =
    WINDOWS &&
    spawnSync(
      shell,
      [
        "-NoProfile",
        "-Command",
        "exit [int](-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator))",
      ],
      { timeout: TIMEOUT },
    ).status === 0;

  it.runIf(elevated)("leaves nobody but administrators able to write", { timeout: TIMEOUT }, () => {
    download();
    const report = `
foreach ($path in '${join(root, "Waylode")}', '${managed}', '${installed}') {
  $acl = Get-Acl -LiteralPath $path
  "owner " + $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
  foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
    "$($rule.AccessControlType) $($rule.IdentityReference.Value) $($rule.FileSystemRights)"
  }
}`;
    const result = install({ real: true, after: report });
    expect(result).toMatchObject({ status: 0 });
    const lines = result.stdout.split(/\r?\n/).filter(Boolean);
    const expected = [
      "owner S-1-5-32-544",
      "Allow S-1-5-32-544 FullControl",
      "Allow S-1-5-18 FullControl",
      "Allow S-1-5-32-545 ReadAndExecute, Synchronize",
    ];
    expect(lines).toHaveLength(3 * expected.length);
    expect(new Set(lines)).toEqual(new Set(expected));
    expect(readFileSync(installed, "utf8")).toBe("new");
  });
});
