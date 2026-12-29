// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::procguard::LockedSpawn;
use std::process::Command;

struct Home {
    _temp: tempfile::TempDir,
    home: PathBuf,
    lease_bin: PathBuf,
    own_bin: PathBuf,
    files: Bootstrap,
}

fn home() -> Home {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let config = root.join("config");
    let files = Bootstrap::under(&config);
    files.ensure(&config).unwrap();
    let made = Home {
        home: root.join("home"),
        lease_bin: config.join("lease-bin"),
        own_bin: root.join("own-bin"),
        files,
        _temp: temp,
    };
    for dir in [&made.home, &made.lease_bin, &made.own_bin] {
        fs::create_dir_all(dir).unwrap();
    }
    made
}

impl Home {
    /// `shell args script` with the startup files in front, and its output lines.
    fn run(
        &self,
        shell: &str,
        args: &[&str],
        script: &str,
        more: &[(&str, &OsStr)],
    ) -> Vec<String> {
        let mut command = Command::new(shell);
        command
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env(super::super::lease_env::BIN_ENV, &self.lease_bin)
            .env("ZDOTDIR", &self.files.zdotdir)
            .env("BASH_ENV", &self.files.bash_env)
            .args(args)
            .arg(script);
        for (name, value) in more {
            command.env(name, value);
        }
        let out = command.output_locked().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The lease folder leads, and the person's folder is still there.
    fn assert_leads(&self, path: &str, what: &str) {
        let entries: Vec<PathBuf> = std::env::split_paths(path).collect();
        assert_eq!(entries.first(), Some(&self.lease_bin), "{what}: {path}");
        assert!(entries.contains(&self.own_bin), "{what}: {path}");
    }

    fn prepend_own(&self) -> String {
        format!("export PATH=\"{}:$PATH\"\n", self.own_bin.display())
    }
}

/// zsh is the default shell on macOS; a Linux host may not have it, and then
/// there is nothing for the zsh files to do there.
fn zsh() -> Option<&'static str> {
    let found = ["/bin/zsh", "/usr/bin/zsh"]
        .into_iter()
        .find(|path| Path::new(path).exists());
    assert!(found.is_some() || !cfg!(target_os = "macos"));
    found
}

#[test]
fn zsh_keeps_the_lease_folder_first_and_zdotdir_the_persons() {
    let Some(zsh) = zsh() else { return };
    let h = home();
    let say = "print -r -- \"$PATH\"; print -r -- \"${ZDOTDIR-unset}\"; \
               print -r -- \"$HISTFILE\"; print -r -- \"$RAN\"";
    for rc in [".zshenv", ".zprofile", ".zshrc", ".zlogin"] {
        fs::write(
            h.home.join(rc),
            format!("{}RAN=\"$RAN {rc}\"\n", h.prepend_own()),
        )
        .unwrap();
    }
    for (args, ran) in [
        (&["-c"][..], " .zshenv"),
        (&["-l", "-c"][..], " .zshenv .zprofile .zlogin"),
        (&["-i", "-c"][..], " .zshenv .zshrc"),
        (&["-l", "-i", "-c"][..], " .zshenv .zprofile .zshrc .zlogin"),
    ] {
        let out = h.run(zsh, args, say, &[]);
        h.assert_leads(&out[0], &format!("{args:?}"));
        assert_eq!(out[1], "unset", "{args:?}");
        assert!(
            !out[2].contains("lease-shim"),
            "{args:?}: history would go to {}",
            out[2]
        );
        assert_eq!(out[3], ran, "{args:?}: each file once, in order");
    }
}

#[test]
fn zsh_reads_the_rest_from_the_folder_the_person_names() {
    let Some(zsh) = zsh() else { return };
    let h = home();
    let dots = h.home.join("dots");
    fs::create_dir_all(&dots).unwrap();
    // Set by their .zshenv, and not exported, as is usual.
    fs::write(h.home.join(".zshenv"), "ZDOTDIR=\"$HOME/dots\"\n").unwrap();
    fs::write(
        dots.join(".zshrc"),
        format!("{}RAN=dots\n", h.prepend_own()),
    )
    .unwrap();
    let say = "print -r -- \"$PATH\"; print -r -- \"$ZDOTDIR\"; print -r -- \"$RAN\"; \
               print -r -- \"${(t)ZDOTDIR}\"; print -r -- \"$HISTFILE\"";
    let out = h.run(zsh, &["-i", "-c"], say, &[]);
    h.assert_leads(&out[0], "their ZDOTDIR");
    assert_eq!(out[1], dots.display().to_string());
    assert_eq!(out[2], "dots");
    assert!(
        !out[3].contains("export"),
        "it was not exported: {}",
        out[3]
    );
    assert!(!out[4].contains("lease-shim"), "{}", out[4]);

    // Given to the launch instead: it is handed over, and stays exported.
    fs::remove_file(h.home.join(".zshenv")).unwrap();
    let out = h.run(
        zsh,
        &["-l", "-i", "-c"],
        say,
        &[(ORIG_ZDOTDIR_ENV, dots.as_os_str())],
    );
    h.assert_leads(&out[0], "the launch's ZDOTDIR");
    assert_eq!(out[1], dots.display().to_string());
    assert_eq!(out[2], "dots");
    assert!(out[3].contains("export"), "{}", out[3]);
}

#[test]
fn bash_keeps_the_lease_folder_first_and_expands_the_persons_bash_env() {
    let h = home();
    fs::write(
        h.home.join("own env.sh"),
        format!("{}RAN=own\n", h.prepend_own()),
    )
    .unwrap();
    let out = h.run(
        "/bin/bash",
        &["-c"],
        "echo \"$PATH\"; echo \"$RAN\"",
        &[(ORIG_BASH_ENV, OsStr::new("$HOME/own env.sh"))],
    );
    h.assert_leads(&out[0], "BASH_ENV");
    assert_eq!(out[1], "own");
}

#[test]
fn a_folder_already_first_is_not_added_again() {
    let h = home();
    let lead = std::env::join_paths([h.lease_bin.as_path(), Path::new("/usr/bin")]).unwrap();
    let out = h.run("/bin/bash", &["-c"], "echo \"$PATH\"", &[("PATH", &lead)]);
    assert_eq!(out[0], lead.to_string_lossy());
}

#[test]
fn the_launch_reads_the_agents_own_environment_and_undoes_itself() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let files = Bootstrap::under(&config);
    let ours = |path: &Path| Some(path.as_os_str().to_os_string());

    // Off: nothing is set and no file is made.
    let theirs = |name: &str| (name == "ZDOTDIR").then(|| OsString::from("/theirs"));
    assert_eq!(launch_env(&config, false, &theirs), []);
    assert!(!config.exists());

    let on = [
        ("ZDOTDIR", ours(&files.zdotdir)),
        (ORIG_ZDOTDIR_ENV, Some("/theirs".into())),
        ("BASH_ENV", ours(&files.bash_env)),
        (ORIG_BASH_ENV, None),
    ];
    assert_eq!(launch_env(&config, true, &theirs), on);
    assert!(files.zdotdir.join(".zshrc").is_file() && files.bash_env.is_file());

    // An agent started from inside such a session: the value set aside stays,
    // and switching the setting off gives it back.
    let nested = |name: &str| {
        on.iter()
            .find(|(have, _)| *have == name)
            .and_then(|(_, value)| value.clone())
    };
    assert_eq!(launch_env(&config, true, &nested), []);
    assert_eq!(
        launch_env(&config, false, &nested),
        [
            ("ZDOTDIR", Some("/theirs".into())),
            (ORIG_ZDOTDIR_ENV, None),
            ("BASH_ENV", None),
            (ORIG_BASH_ENV, None),
        ]
    );
}
