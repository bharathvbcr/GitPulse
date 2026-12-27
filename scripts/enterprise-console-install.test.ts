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
const quoted = (path: string) => `'${path.replaceAll("'", "''")}'`;
const SOURCE = "policy-1.json";
const TIMEOUT = 60_000;
/** What `Get-Acl` says of a folder these commands made. */
const OURS = "O:BAG:SYD:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)";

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
  /** Stands for `ProgramData`. */
  let base: string;
  let downloads: string;
  let managed: string;
  let installed: string;

  beforeEach(() => {
    root = realpathSync.native(mkdtempSync(join(tmpdir(), "waylode-install-")));
    downloads = join(root, "downloads");
    mkdirSync(downloads);
    use(root);
  });
  afterEach(() => rmSync(root, { recursive: true, force: true }));

  function use(folder: string) {
    base = folder;
    managed = join(base, "Waylode", "managed");
    installed = join(managed, "policy.json");
  }

  /** Unless `real`, functions stand in for `icacls`, which fails on `failOn`, and
   *  for `Get-Acl`, which only Windows has and which gives `sddl`. */
  function install({ failOn = "", sddl = OURS, real = false, after = "" } = {}) {
    // The page joins with "\\", which is part of a name on other systems.
    const text = commands("R:\\Waylode\\managed\\policy.json").replaceAll(
      /'R:\\([^']*)'/g,
      (_, path: string) => quoted(join(base, ...path.split("\\"))),
    );
    const stub = `function icacls {
  Add-Content -LiteralPath ${quoted(join(root, "icacls.log"))} $args[0]
  $global:LASTEXITCODE = [int]('${failOn}' -and "$args" -like '*${failOn}*')
}
function Get-Acl { [pscustomobject]@{ Sddl = '${sddl}' } }\n`;
    const script = join(root, "install.ps1");
    writeFileSync(script, `${real ? "" : stub}${text}\n${after}`);
    return run(shell, script, downloads);
  }

  /** Fails with what PowerShell said, which the exit code alone does not show. */
  function succeeds(result: ReturnType<typeof install>) {
    expect(result, `${result.stderr}\n${result.stdout}`).toMatchObject({ status: 0 });
  }

  /** The files and folders whose access was set, by name. */
  const changed = () => {
    const log = join(root, "icacls.log");
    if (!existsSync(log)) return [];
    return readFileSync(log, "utf8").split(/\r?\n/).filter(Boolean).map((path) => path.slice(root.length + 1));
  };
  const old = () => {
    mkdirSync(managed, { recursive: true });
    writeFileSync(installed, "old");
  };
  const download = () => writeFileSync(join(downloads, SOURCE), "new");

  it("installs, and replaces an installed policy", { timeout: TIMEOUT }, () => {
    download();
    succeeds(install());
    expect(readFileSync(installed, "utf8")).toBe("new");
    writeFileSync(installed, "old");
    succeeds(install());
    expect(readFileSync(installed, "utf8")).toBe("new");
    expect(readdirSync(managed)).toEqual(["policy.json"]);
  });

  it("takes brackets in the path as they are, not as a pattern", { timeout: TIMEOUT }, () => {
    // What the pattern would match instead.
    const decoy = join(root, "Datac", "Waylode", "managed", "policy.json");
    mkdirSync(join(decoy, ".."), { recursive: true });
    writeFileSync(decoy, "decoy");
    use(join(root, "Data[corp]"));
    mkdirSync(base);
    download();
    succeeds(install());
    writeFileSync(installed, "old");
    expect(install({ failOn: "/reset" }).status).not.toBe(0);
    expect(readFileSync(installed, "utf8")).toBe("old");
    expect(readdirSync(managed)).toEqual(["policy.json"]);
    succeeds(install());
    expect(readFileSync(installed, "utf8")).toBe("new");
    expect(readdirSync(managed)).toEqual(["policy.json"]);
    expect(readFileSync(decoy, "utf8")).toBe("decoy");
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

  it("leaves no copy behind when the access of the new file cannot be set", { timeout: TIMEOUT }, () => {
    old();
    download();
    expect(install({ failOn: "policy.json.*/setowner" }).status).not.toBe(0);
    expect(readdirSync(managed)).toEqual(["policy.json"]);
    expect(readFileSync(installed, "utf8")).toBe("old");
  });

  it("sets access only on what it made itself", { timeout: TIMEOUT }, () => {
    old();
    download();
    succeeds(install());
    expect(changed()).toHaveLength(2);
    for (const path of changed()) expect(path).toMatch(/policy\.json\.[0-9a-f-]{36}$/);
  });

  it.each([
    ["an ordinary user owns", OURS.replace("O:BA", "O:S-1-5-21-1-2-3-1001")],
    ["others can write to", `${OURS}(A;OICI;0x1301bf;;;AU)`],
    ["inherits permissions", OURS.replace("D:PAI", "D:AI")],
  ])("refuses a folder that %s, and does not change it", { timeout: TIMEOUT }, (_, sddl) => {
    old();
    download();
    const result = install({ sddl });
    expect(result.status).not.toBe(0);
    // The error is wrapped at the width of the console.
    expect(result.stderr.replaceAll(/[\s|]+/g, " ")).toContain("other permissions");
    expect(changed()).toEqual([]);
    expect(readFileSync(installed, "utf8")).toBe("old");
  });

  it("leaves no folder behind when its access cannot be set", { timeout: TIMEOUT }, () => {
    download();
    expect(install({ failOn: "/inheritance:r" }).status).not.toBe(0);
    expect(readdirSync(root).filter((name) => name.startsWith("Waylode"))).toEqual([]);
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
foreach ($path in ${[join(root, "Waylode"), managed, installed].map(quoted).join(", ")}) {
  $acl = Get-Acl -LiteralPath $path
  "owner " + $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
  foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
    "$($rule.AccessControlType) $($rule.IdentityReference.Value) $($rule.FileSystemRights)"
  }
}`;
    const result = install({ real: true, after: report });
    succeeds(result);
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

    // Its own folders pass the check on the next install.
    writeFileSync(join(downloads, SOURCE), "newer");
    succeeds(install({ real: true }));
    expect(readFileSync(installed, "utf8")).toBe("newer");

    // Not once Authenticated Users may write there.
    const grant = spawnSync("icacls", [managed, "/grant", "*S-1-5-11:(OI)(CI)M"], { encoding: "utf8" });
    expect(grant).toMatchObject({ status: 0 });
    download();
    expect(install({ real: true }).status).not.toBe(0);
    expect(readFileSync(installed, "utf8")).toBe("newer");
  });
});
