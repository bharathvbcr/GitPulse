// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which program a command line starts, by the name it is started by. The gate
//! owns this, and the terminal asks the gate.

pub(crate) fn normalized_program(program: &str) -> String {
    let lower = program.to_ascii_lowercase();
    lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .unwrap_or(&lower)
        .to_string()
}

/// Whether argv[0] names git: the program's file name, either path separator
/// accepted, folded by [`normalized_program`] (lower-case, `.exe`/`.cmd`/`.bat`
/// stripped), so `git`, `/usr/bin/GIT`, `C:\Git\bin\git.exe` and `git.cmd` all
/// are. `=git` is read as git.
pub(crate) fn is_git_program(program: &str) -> bool {
    let program = program.strip_prefix('=').unwrap_or(program);
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    // Windows resolves `git.` and `git ` to `git.exe`, so trailing dots and
    // spaces are not part of the name. Unix has no such rule; gating there is
    // over-gating, which fails closed.
    normalized_program(name.trim_end_matches(['.', ' '])) == "git"
}
