//! Cross-platform OS Keychain credential storage for multi-forge and tracker tokens.
//!
//! Supports macOS Keychain (`/usr/bin/security`), Linux Secret Service (`secret-tool`),
//! and Windows Credential Manager (`advapi32.dll` via PowerShell stdin).
//!
//! Security guarantees:
//! - Never triggers interactive macOS unlock dialogs (guarded by
//!   [`crate::harness::login_keychain::refusal`]).
//! - Never passes plaintext secrets on command-line argv (writes via stdin).
//! - Zeroizes all secret buffers in memory on drop.

use crate::engine::process::{build_capture_command, run_bounded_capped};
use std::io::Write as _;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use zeroize::Zeroizing;

const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SECRET_BYTES: usize = 8192;

pub(crate) fn validate_keychain_field(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Invalid keychain field".to_string());
    }
    Ok(())
}

/// Runs a command with a secret payload piped over stdin (never on argv) and bounded wait.
#[cfg_attr(not(any(unix, target_os = "windows")), allow(dead_code))]
fn run_with_stdin_secret(
    mut cmd: std::process::Command,
    label: &str,
    stdin_payload: &Zeroizing<String>,
) -> Result<std::process::Output, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, _guard) =
        crate::procguard::spawn(&mut cmd, label, crate::procguard::Ownership::Owned)
            .map_err(|e| format!("{label} could not be started: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_payload.as_bytes())
            .map_err(|e| format!("Failed writing secret to {label}: {e}"))?;
        let _ = stdin.flush();
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("{label} failed: {e}"))?;
    Ok(output)
}

pub(crate) fn validate_keychain_secret(value: &str) -> Result<&str, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SECRET_BYTES {
        return Err("Invalid keychain secret length".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\0' || c == '\r' || c == '\n')
    {
        return Err("Keychain secret contains disallowed control characters".to_string());
    }
    Ok(trimmed)
}

/// Attempts a non-interactive read from the OS Keychain for `(service, account)`.
/// Returns `Ok(None)` when absent or unavailable on the current platform.
pub(crate) fn load_non_interactive(
    service: &str,
    account: &str,
) -> Result<Option<Zeroizing<String>>, String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        use crate::secitem::{GenericPasswords, SecItems};
        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(None);
        }
        if let Ok(Some(bytes)) = SecItems.read(service, account) {
            let secret = String::from_utf8(bytes)
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?;
            let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
            if !trimmed.is_empty() {
                return Ok(Some(Zeroizing::new(trimmed)));
            }
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Ok(None);
        }
        let cmd = build_capture_command(
            sec,
            &["find-generic-password", "-s", service, "-a", account, "-w"],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Keychain read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        let secret = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?,
        );
        let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Ok(None);
        };
        let _ = Path::new(&tool);
        let cmd = build_capture_command(
            &tool,
            &["lookup", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| format!("Secret service read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        let secret = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?,
        );
        let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = (Path::new(""),);
        let target = format!("{service}:{account}");
        let script = windows_cred_read_script(&target);
        let cmd = build_capture_command(
            "powershell",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(cmd, "powershell", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES)
            .map_err(|e| {
            format!(
                "Windows Credential Manager read failed: {}",
                e.into_message()
            )
        })?;
        if !out.success {
            return Ok(None);
        }
        let secret = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| "Stored token is not valid UTF-8".to_string())?,
        );
        let trimmed = secret.trim_end_matches(['\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    }
}

/// Stores or updates a secret in the OS Keychain / Secret Service / Windows Credential Manager.
/// Never passes the secret on command-line argv.
pub(crate) fn store_secret(
    service: &str,
    account: &str,
    secret: &Zeroizing<String>,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let trimmed = secret.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SECRET_BYTES {
        return Err("Token is empty or exceeds maximum length".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c == '\0') {
        return Err("Token contains disallowed control characters".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(reason) = crate::harness::login_keychain::refusal() {
            return Err(format!("macOS Keychain unavailable: {reason}"));
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS security CLI is not available".to_string());
        }
        let _ = delete_secret(service, account);
        // Feed command via stdin (`security -i`) so the token never appears on argv.
        let escaped_service = escape_security_arg(service);
        let escaped_account = escape_security_arg(account);
        let escaped_secret = escape_security_arg(trimmed);
        let payload = Zeroizing::new(format!(
            "add-generic-password -U -s {escaped_service} -a {escaped_account} -w {escaped_secret}\n"
        ));
        let cmd = build_capture_command(sec, &["-i"], None, &[], None, None);
        let out = run_with_stdin_secret(cmd, "security", &payload)?;
        if !out.status.success() {
            return Err("Failed to store token in macOS Keychain".to_string());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "Linux Secret Service (`secret-tool`) is not installed. Install `libsecret-tools` or set an environment variable."
                    .to_string(),
            );
        };
        let label = format!("Waylode Forge Token ({account})");
        let cmd = build_capture_command(
            &tool,
            &[
                "store", "--label", &label, "service", service, "account", account,
            ],
            None,
            &[],
            None,
            None,
        );
        let payload = Zeroizing::new(trimmed.to_string());
        let out = run_with_stdin_secret(cmd, "secret-tool", &payload)?;
        if !out.status.success() {
            return Err("Failed to store token in Linux Secret Service".to_string());
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let target = format!("{service}:{account}");
        let script = windows_cred_write_script(&target, account);
        let cmd = build_capture_command(
            "powershell",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ],
            None,
            &[],
            None,
            None,
        );
        let payload = Zeroizing::new(trimmed.to_string());
        let out = run_with_stdin_secret(cmd, "powershell", &payload)?;
        if !out.status.success() {
            return Err("Failed to store token in Windows Credential Manager".to_string());
        }
        Ok(())
    }
}

/// Removes a stored secret from the OS Keychain / Secret Service / Windows Credential Manager.
/// Succeeds idempotently if the item is already absent.
pub(crate) fn delete_secret(service: &str, account: &str) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;

    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return Ok(());
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Ok(());
        }
        let cmd = build_capture_command(
            sec,
            &["delete-generic-password", "-s", service, "-a", account],
            None,
            &[],
            None,
            None,
        );
        let _ = run_bounded_capped(cmd, "security", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES);
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Ok(());
        };
        let cmd = build_capture_command(
            &tool,
            &["clear", "service", service, "account", account],
            None,
            &[],
            None,
            None,
        );
        let _ = run_bounded_capped(cmd, "secret-tool", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let target = format!("{service}:{account}");
        let script = windows_cred_delete_script(&target);
        let cmd = build_capture_command(
            "powershell",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ],
            None,
            &[],
            None,
            None,
        );
        let _ = run_bounded_capped(cmd, "powershell", KEYCHAIN_TIMEOUT, None, MAX_SECRET_BYTES);
        Ok(())
    }
}

/// Returns true if a non-empty token is stored in the OS keychain for `(service, account)`.
pub(crate) fn has_secret(service: &str, account: &str) -> bool {
    matches!(load_non_interactive(service, account), Ok(Some(_)))
}

#[cfg(any(target_os = "macos", test))]
fn escape_security_arg(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

#[cfg(any(target_os = "windows", test))]
fn escape_ps_single_quoted(value: &str) -> String {
    value.replace('\'', "''")
}

#[cfg(any(target_os = "windows", test))]
fn windows_cred_type_def() -> &'static str {
    r#"
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class WaylodeCred {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL {
    public uint Flags;
    public uint Type;
    public string TargetName;
    public string Comment;
    public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
    public uint CredentialBlobSize;
    public IntPtr CredentialBlob;
    public uint Persist;
    public uint AttributeCount;
    public IntPtr Attributes;
    public string TargetAlias;
    public string UserName;
  }
  [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  public static extern bool CredRead(string target, uint type, uint reserved, out IntPtr credentialPtr);
  [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  public static extern bool CredWrite([In] ref CREDENTIAL userCredential, [In] uint flags);
  [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  public static extern bool CredDelete(string target, uint type, uint flags);
  [DllImport("advapi32.dll", SetLastError = true)]
  public static extern void CredFree([In] IntPtr buffer);
}
"@
"#
}

#[cfg(any(target_os = "windows", test))]
fn windows_cred_read_script(target: &str) -> String {
    let t = escape_ps_single_quoted(target);
    format!(
        "{}\n$ptr = [IntPtr]::Zero\nif ([WaylodeCred]::CredRead('{t}', 1, 0, [ref]$ptr)) {{\n  try {{\n    $cred = [Runtime.InteropServices.Marshal]::PtrToStructure($ptr, [Type][WaylodeCred+CREDENTIAL])\n    $bytes = New-Object byte[] $cred.CredentialBlobSize\n    [Runtime.InteropServices.Marshal]::Copy($cred.CredentialBlob, $bytes, 0, [int]$cred.CredentialBlobSize)\n    [Console]::Out.Write([Text.Encoding]::Unicode.GetString($bytes))\n  }} finally {{ [WaylodeCred]::CredFree($ptr) }}\n}} else {{ exit 1 }}\n",
        windows_cred_type_def()
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_cred_write_script(target: &str, user: &str) -> String {
    let t = escape_ps_single_quoted(target);
    let u = escape_ps_single_quoted(user);
    format!(
        "{}\n$secret = [Console]::In.ReadToEnd().TrimEnd(\"`r\", \"`n\")\n$bytes = [Text.Encoding]::Unicode.GetBytes($secret)\n$ptr = [Runtime.InteropServices.Marshal]::AllocHGlobal($bytes.Length)\ntry {{\n  [Runtime.InteropServices.Marshal]::Copy($bytes, 0, $ptr, $bytes.Length)\n  $cred = New-Object WaylodeCred+CREDENTIAL\n  $cred.Type = 1\n  $cred.TargetName = '{t}'\n  $cred.UserName = '{u}'\n  $cred.CredentialBlobSize = [uint32]$bytes.Length\n  $cred.CredentialBlob = $ptr\n  $cred.Persist = 2\n  if (-not [WaylodeCred]::CredWrite([ref]$cred, 0)) {{ exit 1 }}\n}} finally {{\n  [Array]::Clear($bytes, 0, $bytes.Length)\n  [Runtime.InteropServices.Marshal]::FreeHGlobal($ptr)\n}}\n",
        windows_cred_type_def()
    )
}

#[cfg(any(target_os = "windows", test))]
fn windows_cred_delete_script(target: &str) -> String {
    let t = escape_ps_single_quoted(target);
    format!(
        "{}\n[void][WaylodeCred]::CredDelete('{t}', 1, 0)\n",
        windows_cred_type_def()
    )
}

/// Stores a secret in the OS Keychain for `(service, account)` without exposing the secret
/// on command-line arguments.
pub(crate) fn save_non_interactive(
    service: &str,
    account: &str,
    secret: &str,
) -> Result<(), String> {
    validate_keychain_field(service)?;
    validate_keychain_field(account)?;
    let clean_secret = validate_keychain_secret(secret)?;

    #[cfg(target_os = "macos")]
    {
        use crate::secitem::{GenericPasswords, SecItems};
        if let Some(reason) = crate::harness::login_keychain::refusal() {
            return Err(format!("OS Keychain is unavailable: {reason}"));
        }
        // Delete any pre-existing item (including one created by `/usr/bin/security`)
        // before adding so the stored item is owned in-process by this app.
        let _ = SecItems.delete(service, account);
        SecItems
            .add(service, account, clean_secret.as_bytes())
            .map_err(|e| format!("Keychain write failed: {e}"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "OS secret service (secret-tool) is not available on this system".to_string(),
            );
        };
        let label = format!("Waylode ({service}: {account})");
        let cmd = build_capture_command(
            &tool,
            &[
                "store", "--label", &label, "service", service, "account", account,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = run_bounded_capped(
            cmd,
            "secret-tool",
            KEYCHAIN_TIMEOUT,
            Some(clean_secret.as_bytes()),
            MAX_SECRET_BYTES,
        )
        .map_err(|e| format!("Secret service write failed: {}", e.into_message()))?;
        if !out.success {
            return Err(format!(
                "Secret service write failed with exit status {:?}",
                out.status_code
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = clean_secret;
        Err("Saving tokens to the OS Keychain is not supported on this platform yet".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_keychain_fields_and_rejects_control_chars() {
        assert!(validate_keychain_field("com.gitpulse.desktop.forge.gitlab").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());
        assert!(validate_keychain_field(&"a".repeat(257)).is_err());
    }

    #[test]
    fn escapes_security_and_powershell_arguments_safely() {
        assert_eq!(escape_security_arg(r#"tok"en\1"#), r#""tok\"en\\1""#);
        assert_eq!(escape_ps_single_quoted("o'reilly"), "o''reilly");
        let script = windows_cred_write_script("svc:host", "host");
        assert!(script.contains("CredWrite"));
        assert!(script.contains("Console]::In.ReadToEnd()"));
        // A quote in the target cannot close the PowerShell string it sits in.
        let read = windows_cred_read_script("svc:o'host");
        assert!(read.contains("CredRead('svc:o''host', 1, 0"));
        let delete = windows_cred_delete_script("svc:o'host");
        assert!(delete.contains("CredDelete('svc:o''host', 1, 0)"));
    }

    #[test]
    fn validates_keychain_fields_and_secrets() {
        assert!(validate_keychain_field("com.gitpulse.desktop.tracker.linear").is_ok());
        assert!(validate_keychain_field("").is_err());
        assert!(validate_keychain_field("bad\nfield").is_err());

        assert_eq!(
            validate_keychain_secret("  lin_api_123  ").unwrap(),
            "lin_api_123"
        );
        assert!(validate_keychain_secret("   ").is_err());
        assert!(validate_keychain_secret("bad\ntoken").is_err());
        assert!(validate_keychain_secret("bad\0token").is_err());
    }

    #[test]
    fn save_rejects_invalid_inputs_before_touching_keychain() {
        assert!(save_non_interactive("", "linear", "lin_api_123").is_err());
        assert!(
            save_non_interactive("com.gitpulse.desktop.tracker.linear", "", "lin_api_123").is_err()
        );
        assert!(
            save_non_interactive("com.gitpulse.desktop.tracker.linear", "linear", "  ").is_err()
        );
        assert!(
            save_non_interactive("com.gitpulse.desktop.tracker.linear", "linear", "bad\ntok")
                .is_err()
        );
    }
}
