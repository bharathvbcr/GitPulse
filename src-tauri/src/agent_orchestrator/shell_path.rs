//! Non-mutating login-shell `PATH` probe for `~/.local/bin`.
//!
//! Waylode never auto-edits user shell rc files (`~/.zshrc`, `~/.bashrc`,
//! `config.fish`). Instead, this module inspects whether `~/.local/bin` is
//! present in the user's login shell `PATH` and returns a copyable export
//! snippet when missing.

use super::types::ShellPathProbe;
use crate::engine::process;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const SHELL_PROBE_DEADLINE: Duration = Duration::from_secs(3);
const SHELL_PROBE_OUTPUT_CAP: usize = 8 * 1024;

/// Detects the user's login shell name (`zsh`, `bash`, `fish`, etc.).
pub fn detect_shell_name(shell_env: Option<&str>) -> String {
    let raw = shell_env.unwrap_or(if cfg!(windows) { "powershell" } else { "zsh" });
    Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("sh")
        .to_string()
}

/// Builds the copyable shell command to add `~/.local/bin` to `PATH`.
pub fn export_command_for_shell(shell_name: &str) -> String {
    match shell_name {
        "fish" => "fish_add_path ~/.local/bin".to_string(),
        "powershell" | "pwsh" => r#"$env:PATH = "$HOME\.local\bin;$env:PATH""#.to_string(),
        _ => r#"export PATH="$HOME/.local/bin:$PATH""#.to_string(),
    }
}

/// Checks whether `target_dir` appears in a `PATH`-formatted string.
pub fn path_contains_dir(path_env: &str, target_dir: &Path) -> bool {
    let canonical_target = std::fs::canonicalize(target_dir).ok();
    for entry in std::env::split_paths(path_env) {
        if entry == target_dir {
            return true;
        }
        if let (Some(ref ct), Ok(ce)) = (&canonical_target, std::fs::canonicalize(&entry)) {
            if ct == &ce {
                return true;
            }
        }
    }
    false
}

/// Evaluates `ShellPathProbe` from an already-resolved `PATH` string (used by tests and production).
pub fn evaluate_shell_path(
    home: &Path,
    cargo_bin: &Path,
    shell_name: &str,
    resolved_path: &str,
) -> ShellPathProbe {
    let local_bin = home.join(".local").join("bin");
    let ok = path_contains_dir(resolved_path, &local_bin);
    let shadowed_by_cargo = cargo_bin.join(bin_name("waylode-mcp")).is_file()
        || cargo_bin.join(bin_name("waylode-hook")).is_file();

    let summary = if ok {
        if shadowed_by_cargo {
            format!("~/.local/bin on {shell_name} PATH (older ~/.cargo/bin copy detected)")
        } else {
            format!("~/.local/bin on {shell_name} PATH")
        }
    } else {
        format!("~/.local/bin missing in {shell_name}")
    };

    ShellPathProbe {
        ok,
        shell_name: shell_name.to_string(),
        local_bin_dir: local_bin.to_string_lossy().into_owned(),
        summary,
        export_command: export_command_for_shell(shell_name),
        shadowed_by_cargo,
    }
}

fn bin_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Probes the user's login shell `PATH` without modifying any shell rc files.
pub fn probe_login_shell_path(home: &Path, cargo_bin: &Path) -> ShellPathProbe {
    let shell_env = std::env::var("SHELL").ok();
    let shell_name = detect_shell_name(shell_env.as_deref());

    #[cfg(unix)]
    let resolved_path = {
        let shell_bin = shell_env
            .as_deref()
            .filter(|s| !s.is_empty() && Path::new(s).is_file())
            .unwrap_or("/bin/sh");
        let mut cmd = Command::new(shell_bin);
        // Login shell (-l) prints PATH without executing interactive prompts.
        cmd.args(["-l", "-c", "printf '%s' \"$PATH\""]);
        cmd.current_dir(std::env::temp_dir());
        match process::run_bounded_capped(
            cmd,
            shell_bin,
            SHELL_PROBE_DEADLINE,
            None,
            SHELL_PROBE_OUTPUT_CAP,
        ) {
            Ok(run) if run.success => String::from_utf8_lossy(&run.stdout).trim().to_string(),
            _ => std::env::var("PATH").unwrap_or_default(),
        }
    };

    #[cfg(not(unix))]
    let resolved_path = std::env::var("PATH").unwrap_or_default();

    evaluate_shell_path(home, cargo_bin, &shell_name, &resolved_path)
}
