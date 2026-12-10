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
    expect(tauriConf.bundle.resources).toEqual({ "../plugins/waylode/": "plugin/" });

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

    // Pre-install must fall back to $R0 (UninstallString) when manufacturer keys
    // are absent, and check HKLM uninstall entries for machine-wide GitPulse installs.
    expect(hookText).toContain("StrCpy $R3 $R0");
    expect(hookText).toContain('\\uninstall.exe');
    expect(hookText).toContain('HKLM "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\GitPulse"');
    expect(hookText).toContain('EnumRegKey $R4 HKLM "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall"');

    // NSIS uninstall hooks must stop all auxiliary helper daemons before file removal
    // and clean up Waylode and legacy GitPulse autostart registry keys.
    expect(hookText).toContain("!macro NSIS_HOOK_PREUNINSTALL");
    expect(hookText).toContain("!macro NSIS_HOOK_POSTUNINSTALL");
    expect(hookText).toContain("wayloded.exe");
    expect(hookText).toContain("waylode-mcp.exe");
    expect(hookText).toContain("waylode-ptyd.exe");
    expect(hookText).toContain(
      'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "Waylode"',
    );
    expect(hookText).toContain(
      'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run" "Waylode"',
    );
    expect(hookText).toContain(
      'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "GitPulse"',
    );
    expect(hookText).toContain(
      'DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run" "GitPulse"',
    );
  });

  it("configures bundle.windows.signCommand in tauri.windows.conf.json pointing to scripts/windows-sign.mjs", () => {
    const winConfPath = path.join(REPO_ROOT, "src-tauri", "tauri.windows.conf.json");
    const winConf = JSON.parse(readFileSync(winConfPath, "utf8")) as {
      bundle?: { windows?: { signCommand?: { cmd?: string; args?: string[] } | string } };
    };
    const signCmd = winConf.bundle?.windows?.signCommand;
    expect(signCmd).toBeDefined();
    expect(existsSync(path.join(REPO_ROOT, "scripts", "windows-sign.mjs"))).toBe(true);
    if (typeof signCmd === "string") {
      expect(signCmd).toContain("windows-sign.mjs");
      expect(signCmd).toContain("%1");
    } else {
      expect(signCmd?.cmd).toBe("node");
      expect(signCmd?.args?.join(" ")).toContain("windows-sign.mjs");
      expect(signCmd?.args).toContain("%1");
    }
  });
});
