// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const TAURI_CONF_PATH = path.join(REPO_ROOT, "src-tauri", "tauri.conf.json");

/**
 * Compute RFC 4122 UUIDv5 (DNS namespace) matching tauri-bundler's WiX
 * UpgradeCode derivation (`Uuid::new_v5(&Uuid::NAMESPACE_DNS, format!("{product_name}.exe.app.x64").as_bytes())`).
 */
function tauriWixUpgradeCodeV5(productName: string): string {
  // RFC 4122 DNS namespace UUID: 6ba7b810-9dad-11d1-80b4-00c04fd430c8
  const dnsNs = Buffer.from("6ba7b8109dad11d180b400c04fd430c8", "hex");
  const name = Buffer.from(`${productName}.exe.app.x64`, "utf8");
  const digest = createHash("sha1").update(dnsNs).update(name).digest();
  const bytes = Buffer.from(digest.subarray(0, 16));
  bytes[6] = (bytes[6] & 0x0f) | 0x50; // version 5
  bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant RFC 4122
  const hex = bytes.toString("hex");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20, 32)}`;
}

describe("Windows installer upgrade continuity", () => {
  const tauriConf = JSON.parse(readFileSync(TAURI_CONF_PATH, "utf8")) as {
    productName: string;
    mainBinaryName: string;
    identifier: string;
    bundle: {
      targets?: string[];
      longDescription?: string;
      resources?: Record<string, string>;
      windows?: {
        wix?: { version?: string; upgradeCode?: string };
        nsis?: { installerHooks?: string };
      };
    };
  };

  it("pins bundle.windows.wix.upgradeCode to legacy GitPulse UUIDv5 GUID", () => {
    const legacyGitPulseUpgradeCode = tauriWixUpgradeCodeV5("GitPulse");
    expect(legacyGitPulseUpgradeCode).toBe("b6ba8858-9476-58c2-a749-8f985b9a9d0a");
    expect(tauriConf.bundle.windows?.wix?.upgradeCode).toBe(legacyGitPulseUpgradeCode);
  });

  it("configures Waylode product identity and NSIS pre-install cleanup hook", () => {
    expect(tauriConf.productName).toBe("Waylode");
    expect(tauriConf.mainBinaryName).toBe("waylode");
    expect(tauriConf.identifier).toBe("dev.vbcr.waylode");
    expect(tauriConf.bundle.longDescription).toMatch(/^Waylode is\b/);
    // The plugin package, and the shared-contracts manifest that
    // tool_install::expected_contract_manifest reads from the bundle's
    // `contracts/manifest.json` (check:contracts requires the entry).
    expect(tauriConf.bundle.resources).toEqual({
      "../plugins/waylode/": "plugin/",
      "../packages/shared-contracts/manifest.json": "contracts/manifest.json",
    });

    const hookRel = tauriConf.bundle.windows?.nsis?.installerHooks;
    expect(hookRel).toBe("windows/nsis-hooks.nsh");
    const hookPath = path.join(REPO_ROOT, "src-tauri", hookRel!);
    expect(existsSync(hookPath)).toBe(true);
    const hookText = readFileSync(hookPath, "utf8");
    expect(hookText).toContain("!macro NSIS_HOOK_PREINSTALL");
    expect(hookText).toContain("Uninstall\\GitPulse");
    expect(hookText).toContain("Software\\vbcr\\GitPulse");
    expect(hookText).toContain("Software\\gitpulse\\GitPulse");
    // Autostart Run\GitPulse must respect Windows StartupApproved\Run disabled
    // state (odd leading byte) and migrate enabled entries to Run\Waylode
    // before the legacy uninstaller runs.
    const readRun = hookText.indexOf('ReadRegStr $R3 HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "GitPulse"');
    const checkApproved = hookText.indexOf("advapi32::RegGetValueW");
    const oddByteCheck = hookText.indexOf("IntOp $R5 $R8 & 1");
    const guardEnabled = hookText.indexOf("${If} $R5 == 0");
    const writeRun = hookText.indexOf(
      'WriteRegStr HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "Waylode" \'"$INSTDIR\\waylode.exe" --background\'',
    );
    const deleteRun = hookText.indexOf('DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "GitPulse"');
    const initRc = hookText.indexOf('StrCpy $R2 "1"');
    const clearErrors = hookText.indexOf("\n        ClearErrors\n");
    const execUninst = hookText.indexOf('ExecWait \'"$R1\\uninstall.exe"');
    const checkNoErrors = hookText.indexOf("${IfNot} ${Errors}");
    expect(readRun).toBeGreaterThan(-1);
    expect(checkApproved).toBeGreaterThan(readRun);
    expect(oddByteCheck).toBeGreaterThan(checkApproved);
    expect(guardEnabled).toBeGreaterThan(oddByteCheck);
    expect(writeRun).toBeGreaterThan(guardEnabled);
    expect(deleteRun).toBeGreaterThan(writeRun);
    expect(hookText).toContain("${If} $R1 != \"\"");
    expect(initRc).toBeGreaterThan(deleteRun);
    expect(clearErrors).toBeGreaterThan(initRc);
    expect(execUninst).toBeGreaterThan(clearErrors);
    expect(checkNoErrors).toBeGreaterThan(execUninst);
  });

  /** The hook file's code: whole-line comments out, so prose cannot satisfy or trip an assertion. */
  const hooks = readFileSync(path.join(REPO_ROOT, "src-tauri", "windows", "nsis-hooks.nsh"), "utf8")
    .split("\n")
    .filter((line) => !/^\s*;/.test(line))
    .join("\n");
  const macro = (name: string) => {
    const start = new RegExp(`^!macro ${name}(?: .*)?$`, "m").exec(hooks);
    if (!start) return "";
    return hooks.slice(start.index + start[0].length, hooks.indexOf("\n!macroend", start.index));
  };

  it("covers every helper program Windows ships, and only those", () => {
    const manifest = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
    const bins = [...manifest.matchAll(/^\[\[bin\]\]\nname = "([^"]+)"$/gm)].map((match) => match[1]);
    // The app is Tauri's to close; the terminal host has no Windows build.
    const helpers = bins.filter((name) => name !== "waylode" && name !== "waylode-ptyd").map((name) => `${name}.exe`);
    expect(helpers.length).toBeGreaterThan(0);
    const listed = [...macro("WAYLODE_FOR_EACH_HELPER").matchAll(/!insertmacro \$\{ACTION\} "([^"]+)"/g)].map((match) => match[1]);
    expect(listed.sort()).toEqual(helpers.sort());
  });

  it("moves a running helper aside and puts a copy back at once, closing nothing", () => {
    expect(hooks).not.toMatch(/taskkill|TerminateProcess|KillProcess|msiexec/i);
    const install = macro("NSIS_HOOK_PREINSTALL");
    const aside = install.indexOf("!insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_MOVE_ASIDE_FOR_INSTALL");
    expect(aside).toBeGreaterThan(-1);
    expect(install.indexOf("ReadRegStr")).toBeGreaterThan(aside);
    expect(install.indexOf("ExecWait")).toBeGreaterThan(aside);
    expect(macro("WAYLODE_MOVE_ASIDE_FOR_INSTALL")).toContain('!insertmacro WAYLODE_MOVE_ASIDE "${NAME}" "$INSTDIR"');

    // Tauri can still be cancelled after this hook, so the copy follows the
    // rename directly, and a failed copy puts the original back.
    const steps = macro("WAYLODE_MOVE_ASIDE").split("\n").map((line) => line.trim());
    const at = (line: string, from = 0) => steps.indexOf(line, from);
    const locked = at('FileOpen $R0 "$INSTDIR\\${NAME}" a');
    const rename = at('Rename "$INSTDIR\\${NAME}" "$R1"');
    const copy = at('CopyFiles /SILENT "$R1" "$INSTDIR\\${NAME}"');
    const failed = at("${If} ${Errors}", copy);
    const restore = at('Rename "$R1" "$INSTDIR\\${NAME}"');
    expect(steps[locked + 1]).toBe("${If} ${Errors}");
    expect(rename).toBeGreaterThan(locked);
    expect(copy).toBeGreaterThan(rename);
    expect(failed).toBe(copy + 1);
    expect(restore).toBeGreaterThan(failed);
    // The one delete under a helper's own name clears a failed copy, right before the original returns.
    const deletes = steps.flatMap((line, index) => (line === 'Delete "$INSTDIR\\${NAME}"' ? [index] : []));
    expect(deletes).toEqual([restore - 1]);
  });

  it("restores a missing helper before it deletes the old files, and deletes nothing before an uninstall", () => {
    const settle = macro("WAYLODE_SETTLE_HELPER");
    const back = settle.indexOf('Rename "$INSTDIR\\${NAME}.waylode-old" "$INSTDIR\\${NAME}"');
    expect(back).toBeGreaterThan(settle.indexOf('${IfNot} ${FileExists} "$INSTDIR\\${NAME}"'));
    expect(settle.indexOf('Delete "$INSTDIR\\${NAME}.waylode-old*"')).toBeGreaterThan(back);
    expect(macro("NSIS_HOOK_POSTINSTALL")).toContain("!insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_SETTLE_HELPER");

    // A cancelled uninstall leaves the app installed, so its helpers must survive it.
    const before = macro("NSIS_HOOK_PREUNINSTALL");
    expect(before.trim()).toBe("!insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_MOVE_ASIDE_FOR_UNINSTALL");
    expect(macro("WAYLODE_MOVE_ASIDE_FOR_UNINSTALL").trim()).toBe('!insertmacro WAYLODE_MOVE_ASIDE "${NAME}" "$TEMP"');
    expect(macro("NSIS_HOOK_POSTUNINSTALL")).toContain("!insertmacro WAYLODE_FOR_EACH_HELPER WAYLODE_DELETE_OLD_HELPER");
    for (const line of macro("WAYLODE_DELETE_OLD_HELPER").trim().split("\n")) {
      expect(line.trim()).toMatch(/^Delete "\$(?:INSTDIR|TEMP)\\\$\{NAME\}\.waylode-old\*"$/);
    }
    // Only ever an empty folder.
    expect(macro("NSIS_HOOK_POSTUNINSTALL")).toContain('RMDir "$INSTDIR"');
    expect(hooks).not.toMatch(/RMDir \/r/i);
  });

  it("asks before it runs a GitPulse uninstaller found only through its uninstall entry", () => {
    const install = macro("NSIS_HOOK_PREINSTALL");
    // An update runs in passive mode and must not wait on a question.
    const fallback = install.slice(install.indexOf("${ElseIf} $PassiveMode <> 1"));
    const order = [
      '${If} $R7 == "uninstall.exe"',
      '${AndIf} ${FileExists} "$R8"',
      "MessageBox MB_YESNO",
      `ExecWait '"$R8" /S _?=$R9' $R2`,
      '${AndIf} $R2 == "0"',
      '${IfNot} ${FileExists} "$R8"',
      'DeleteRegKey HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\GitPulse"',
    ].map((text) => fallback.indexOf(text));
    expect(order[0]).toBeGreaterThan(-1);
    expect(order).toEqual([...order].sort((a, b) => a - b));
    const question = fallback.split("\n").find((line) => line.includes("MessageBox")) ?? "";
    expect(question).toContain("/SD IDNO IDYES");
    expect(question).toContain("$R9");
    expect(hooks.split("MessageBox")).toHaveLength(2);
  });

  it("leaves the installer's registers as it found them", () => {
    for (const name of ["NSIS_HOOK_PREINSTALL", "WAYLODE_MOVE_ASIDE"]) {
      const body = macro(name);
      const pushed = [...body.matchAll(/^\s*Push (\S+)$/gm)].map((match) => match[1]);
      const popped = [...body.matchAll(/^\s*Pop (\S+)$/gm)].map((match) => match[1]);
      expect(pushed.length, name).toBeGreaterThan(0);
      // System::Alloc returns its address on the stack, so each one is popped too.
      expect(popped.length, name).toBe(pushed.length + body.split("System::Alloc ").length - 1);
      expect(popped.slice(-pushed.length), name).toEqual([...pushed].reverse());
    }
  });

  it("still ships both Windows installers", () => {
    expect(tauriConf.bundle.targets).toEqual(expect.arrayContaining(["nsis", "msi"]));
  });
});
