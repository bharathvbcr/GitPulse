import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const TAURI_CONF_PATH = path.join(REPO_ROOT, "src-tauri", "tauri.conf.json");

describe("Windows installer upgrade continuity", () => {
  const tauriConf = JSON.parse(readFileSync(TAURI_CONF_PATH, "utf8")) as {
    productName: string;
    mainBinaryName: string;
    identifier: string;
    bundle: {
      longDescription?: string;
      resources?: Record<string, string>;
      targets?: string | string[];
      windows?: {
        wix?: { version?: string; upgradeCode?: string };
        nsis?: { installerHooks?: string; installMode?: string };
      };
    };
  };

  it("ships only NSIS on Windows with installMode both and no WiX/MSI config", () => {
    expect(tauriConf.bundle.windows?.wix).toBeUndefined();
    expect(tauriConf.bundle.windows?.nsis?.installMode).toBe("both");
    expect(Array.isArray(tauriConf.bundle.targets)).toBe(true);
    expect(tauriConf.bundle.targets).toContain("nsis");
    expect(tauriConf.bundle.targets).not.toContain("msi");
  });

  it("configures Waylode product identity and NSIS pre-install, migration, and uninstall hooks", () => {
    expect(tauriConf.productName).toBe("Waylode");
    expect(tauriConf.mainBinaryName).toBe("waylode");
    expect(tauriConf.identifier).toBe("dev.vbcr.waylode");
    expect(tauriConf.bundle.longDescription).toMatch(/^Waylode is\b/);
    expect(tauriConf.bundle.resources).toEqual({ "../plugins/waylode/": "plugin/" });

    const hookRel = tauriConf.bundle.windows?.nsis?.installerHooks;
    expect(hookRel).toBe("windows/nsis-hooks.nsh");
    const hookPath = path.join(REPO_ROOT, "src-tauri", hookRel!);
    expect(existsSync(hookPath)).toBe(true);
    const hookText = readFileSync(hookPath, "utf8");
    expect(hookText).toContain("!macro NSIS_HOOK_PREINSTALL");
    expect(hookText).toContain("!macro NSIS_HOOK_PREUNINSTALL");
    expect(hookText).toContain("!macro NSIS_HOOK_POSTUNINSTALL");
    expect(hookText).toContain("Uninstall\\GitPulse");
    expect(hookText).toContain("Software\\vbcr\\GitPulse");
    expect(hookText).toContain("Software\\gitpulse\\GitPulse");

    // Helper daemons (wayloded, waylode-mcp, waylode-ptyd) must be stopped in
    // both pre-install and pre-uninstall hooks.
    expect(hookText).toContain("wayloded.exe");
    expect(hookText).toContain("waylode-mcp.exe");
    expect(hookText).toContain("waylode-ptyd.exe");
    const preInstallStart = hookText.indexOf("!macro NSIS_HOOK_PREINSTALL");
    const preUninstallStart = hookText.indexOf("!macro NSIS_HOOK_PREUNINSTALL");
    const postUninstallStart = hookText.indexOf("!macro NSIS_HOOK_POSTUNINSTALL");
    expect(preInstallStart).toBeGreaterThan(-1);
    expect(preUninstallStart).toBeGreaterThan(preInstallStart);
    expect(postUninstallStart).toBeGreaterThan(preUninstallStart);

    const preInstallBody = hookText.slice(preInstallStart, preUninstallStart);
    const preUninstallBody = hookText.slice(preUninstallStart, postUninstallStart);
    const postUninstallBody = hookText.slice(postUninstallStart);

    expect(preInstallBody).toContain("!insertmacro WAYLODE_STOP_HELPERS");
    expect(preUninstallBody).toContain("!insertmacro WAYLODE_STOP_HELPERS");

    // Post-uninstall must clean up Waylode autostart entries from HKCU without
    // deleting user profile directories (%APPDATA%\Waylode or %APPDATA%\GitPulse).
    expect(postUninstallBody).toContain(
      'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "Waylode"',
    );
    expect(postUninstallBody).toContain(
      'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run" "Waylode"',
    );
    expect(hookText).not.toMatch(/RMDir\s+.*(?:APPDATA|Waylode)/i);

    // Autostart Run\GitPulse must respect Windows StartupApproved\Run disabled
    // state (odd leading byte) and migrate enabled entries to Run\Waylode
    // before the legacy uninstaller runs.
    const readRun = preInstallBody.indexOf('ReadRegStr $R3 HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "GitPulse"');
    const checkApproved = preInstallBody.indexOf("advapi32::RegGetValueW");
    const oddByteCheck = preInstallBody.indexOf("IntOp $R5 $R8 & 1");
    const guardEnabled = preInstallBody.indexOf("${If} $R5 == 0");
    const writeRun = preInstallBody.indexOf(
      'WriteRegStr HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "Waylode" \'"$INSTDIR\\waylode.exe" --background\'',
    );
    const deleteRun = preInstallBody.indexOf('DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "GitPulse"');
    const initRc = preInstallBody.indexOf('StrCpy $R2 "1"');
    const clearErrors = preInstallBody.indexOf("\n        ClearErrors\n", initRc);
    const execUninst = preInstallBody.indexOf('ExecWait \'"$R1\\uninstall.exe"');
    const checkNoErrors = preInstallBody.indexOf("${IfNot} ${Errors}", execUninst);
    expect(readRun).toBeGreaterThan(-1);
    expect(checkApproved).toBeGreaterThan(readRun);
    expect(oddByteCheck).toBeGreaterThan(checkApproved);
    expect(guardEnabled).toBeGreaterThan(oddByteCheck);
    expect(writeRun).toBeGreaterThan(guardEnabled);
    expect(deleteRun).toBeGreaterThan(writeRun);
    expect(preInstallBody).toContain("${If} $R1 != \"\"");
    expect(initRc).toBeGreaterThan(deleteRun);
    expect(clearErrors).toBeGreaterThan(initRc);
    expect(execUninst).toBeGreaterThan(clearErrors);
    expect(checkNoErrors).toBeGreaterThan(execUninst);

    // Must honor $R0 UninstallString even when manufacturer keys are absent.
    expect(preInstallBody).toContain("StrCpy $R8 $R0");
    expect(preInstallBody).toContain('ExecWait \'"$R8" /S\' $R2');

    // Must detect and remove legacy GitPulse and Waylode MSI installations in
    // both HKCU and HKLM via msiexec /x, handling UAC elevation for HKLM.
    expect(preInstallBody).toContain("!insertmacro WAYLODE_UNINSTALL_MSI HKCU");
    expect(preInstallBody).toContain("!insertmacro WAYLODE_UNINSTALL_MSI HKLM");
    expect(hookText).toContain('"WindowsInstaller"');
    expect(hookText).toContain('$R3 == "Waylode"');
    expect(hookText).toContain('$R3 == "GitPulse"');
    expect(hookText).toContain('msiexec.exe" /x $R1');
    expect(hookText).toContain('ExecShellWait "runas" "$SYSDIR\\msiexec.exe"');
  });
});
