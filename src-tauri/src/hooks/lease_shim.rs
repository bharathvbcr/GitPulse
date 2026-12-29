// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shell startup files that keep the build-lease folder first on PATH, for
//! agents that have no `CLAUDE_ENV_FILE` (Codex, Antigravity, Cursor, Gemini).
//! Off unless `host_load_leases.shell_shim` is on.
//!
//! An agent is launched with the folder first on PATH, but each tool command
//! runs in a new shell, and the person's own startup files can put
//! `~/.cargo/bin` or a Node folder ahead of it again. These files stand in front
//! of the person's: each runs theirs, then puts the folder back.
//!
//! What they leave as they found it:
//!
//! * The person's own files are read, never written.
//! * zsh's `ZDOTDIR` is the person's while their files run and once startup is
//!   over, so `.zcompdump`, history and anything they start use their folder.
//!   Only between two startup files does it name Waylode's, unexported, because
//!   that is how zsh is made to read the next one.
//! * A `ZDOTDIR` their `.zshenv` sets is where the rest of their files are read.
//!
//! None of this is evidence that a command is leased: a command can change its
//! PATH after startup. The command gate and the session brief go on counting
//! only a recorded PATH line (`lease_wrapper::session_has_path`).

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use super::advisory_once::{private_dir, write_private_atomic};

/// The person's own `ZDOTDIR` and `BASH_ENV`, for the files here to hand over to.
pub const ORIG_ZDOTDIR_ENV: &str = "WAYLODE_ORIG_ZDOTDIR";
pub const ORIG_BASH_ENV: &str = "WAYLODE_ORIG_BASH_ENV";

const HEADER: &str = "# Managed by Waylode: keeps the build-lease folder first on PATH.\n";

/// Read by zsh and bash. An entry already first is left alone.
const PREPEND: &str = r#"__wl_bin="${WAYLODE_LEASE_BIN:-}"
if [ -n "$__wl_bin" ] && [ -d "$__wl_bin" ]; then
  case "$PATH:" in
    "$__wl_bin:"*) ;;
    *) export PATH="$__wl_bin:$PATH" ;;
  esac
fi
unset __wl_bin
"#;

/// The first file zsh reads: what ZDOTDIR is for the person.
const ZSH_BEGIN: &str = r#"typeset -g __wl_shim="$ZDOTDIR" __wl_zdot="${WAYLODE_ORIG_ZDOTDIR-}"
typeset -g __wl_zdot_set=${+WAYLODE_ORIG_ZDOTDIR} __wl_zdot_exported=1
builtin unset WAYLODE_ORIG_ZDOTDIR
"#;

/// Gives ZDOTDIR back, exported only if it was.
const ZSH_RESTORE: &str = r#"builtin unset ZDOTDIR
if [[ "$__wl_zdot_set" == 1 ]]; then
  typeset -g ZDOTDIR="$__wl_zdot"
  if [[ "$__wl_zdot_exported" == 1 ]]; then
    export ZDOTDIR
  fi
fi
"#;

/// macOS's /etc/zshrc names the history file from ZDOTDIR just before .zshrc.
const ZSH_HISTORY: &str = r#"if [[ "${HISTFILE-}" == "$__wl_shim/.zsh_history" ]]; then
  HISTFILE="${ZDOTDIR:-$HOME}/.zsh_history"
fi
"#;

/// The body of one zsh startup file. `more` is the condition under which zsh
/// still has another of these files to read.
fn zsh_script(rc: &str, more: &str) -> String {
    let begin = if rc == ".zshenv" { ZSH_BEGIN } else { "" };
    let history = if rc == ".zshrc" { ZSH_HISTORY } else { "" };
    format!(
        r#"{HEADER}{begin}{ZSH_RESTORE}{history}if [[ -r "${{ZDOTDIR:-$HOME}}/{rc}" ]]; then
  builtin source "${{ZDOTDIR:-$HOME}}/{rc}"
fi
{PREPEND}if [[ -o rcs && ( {more} ) ]]; then
  __wl_zdot="${{ZDOTDIR-}}"
  __wl_zdot_set=${{+ZDOTDIR}}
  if [[ "${{(t)ZDOTDIR-}}" == *export* ]]; then
    __wl_zdot_exported=1
  else
    __wl_zdot_exported=0
  fi
  builtin unset ZDOTDIR
  typeset -g ZDOTDIR="$__wl_shim"
else
  builtin unset __wl_shim __wl_zdot __wl_zdot_set __wl_zdot_exported
fi
"#
    )
}

/// What a non-interactive bash reads (`BASH_ENV`). bash expands the variable's
/// value before it opens the file, so the person's is expanded here too.
const BASH_SCRIPT: &str = r#"__wl_env="${WAYLODE_ORIG_BASH_ENV:-}"
case "$__wl_env" in
  *[\"\\]*) ;;
  *) eval "__wl_env=\"$__wl_env\"" ;;
esac
if [ -n "$__wl_env" ] && [ -r "$__wl_env" ]; then
  . "$__wl_env"
fi
unset __wl_env
"#;

/// Where the startup files are, under `<config>/lease-shim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bootstrap {
    pub zdotdir: PathBuf,
    pub bash_env: PathBuf,
}

impl Bootstrap {
    pub fn under(config_dir: &Path) -> Self {
        let root = config_dir.join("lease-shim");
        Self {
            zdotdir: root.join("zdotdir"),
            bash_env: root.join("bash_env.sh"),
        }
    }

    /// Writes the files that are missing or differ.
    pub fn ensure(&self, config_dir: &Path) -> Result<(), String> {
        fs::create_dir_all(config_dir)
            .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
        let root = config_dir.join("lease-shim");
        for dir in [&root, &self.zdotdir] {
            private_dir(dir).map_err(|e| format!("cannot use {}: {e}", dir.display()))?;
        }
        for (rc, more) in [
            (".zshenv", "-o login || -o interactive"),
            (".zprofile", "-o login"),
            (".zshrc", "-o login"),
            (".zlogin", "1 == 0"),
        ] {
            put(&self.zdotdir, rc, &zsh_script(rc, more))?;
        }
        put(
            &root,
            "bash_env.sh",
            &format!("{HEADER}{BASH_SCRIPT}{PREPEND}"),
        )
    }
}

fn put(dir: &Path, name: &str, text: &str) -> Result<(), String> {
    let path = dir.join(name);
    if fs::read(&path).is_ok_and(|have| have == text.as_bytes()) {
        return Ok(());
    }
    write_private_atomic(dir, name, text.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The variables that put the startup files in front of the person's for an
/// agent about to start, or, with `on` false, that take away ones it would
/// inherit. `env_of` reads the environment the agent is started with, not this
/// process's: a launch may set its own `ZDOTDIR`. `None` for a value means
/// "remove it".
pub fn launch_env(
    config_dir: &Path,
    on: bool,
    env_of: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<(&'static str, Option<OsString>)> {
    let files = Bootstrap::under(config_dir);
    let on = on
        && match files.ensure(config_dir) {
            Ok(()) => true,
            Err(why) => {
                log::warn!(target: "leases", "the lease shell startup files are not used: {why}");
                false
            }
        };
    let mut vars = Vec::new();
    for (name, orig, ours) in [
        ("ZDOTDIR", ORIG_ZDOTDIR_ENV, files.zdotdir.as_os_str()),
        ("BASH_ENV", ORIG_BASH_ENV, files.bash_env.as_os_str()),
    ] {
        let theirs = env_of(name).filter(|value| !value.is_empty());
        // Started from inside a session that has them: the person's own value
        // is already set aside.
        let inherited = theirs.as_deref() == Some(OsStr::new(ours));
        match (on, inherited) {
            (true, false) => {
                vars.push((name, Some(ours.to_os_string())));
                vars.push((orig, theirs));
            }
            (false, true) => {
                vars.push((name, env_of(orig)));
                vars.push((orig, None));
            }
            (true, true) | (false, false) => {}
        }
    }
    vars
}

#[cfg(test)]
#[path = "lease_shim_tests.rs"]
mod tests;
