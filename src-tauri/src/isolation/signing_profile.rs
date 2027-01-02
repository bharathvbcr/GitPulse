// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The program and key that sign for sandboxed sessions: what the person
//! confirmed, and the checks that hold the signer to it.
//!
//! A sandboxed session runs as the person, so file permissions do not keep it
//! from their files; its write rules do. A confirmed profile therefore holds the
//! program's real path and a digest of its content, both compared again before
//! every signature, and a session that can write the program, the key, gpg's
//! folder or the saved policy does not get to sign at all.

use crate::engine::process::canonicalize_plain;
use crate::isolation::git_signing_broker::HostSigner;
use crate::isolation::policy::{
    resolve_git_toplevel, HostSigningProfile, IsolationPolicy, IsolationSpawnSpec, SigningFormat,
};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Homebrew's folders. They belong to the person and Apple silicon's is a Git
/// checkout, so a program in one is judged by what the session can write: the
/// whole folder, because the program loads its libraries from it.
pub const HOMEBREW_PREFIXES: &[&str] =
    &["/opt/homebrew", "/usr/local", "/home/linuxbrew/.linuxbrew"];

/// Where a program named without a path is looked for when the person's
/// settings are read. What is found is only offered, never run unconfirmed.
const SEARCH_DIRS: &[&str] = &[
    "/usr/bin",
    "/bin",
    "/usr/local/bin",
    "/opt/homebrew/bin",
    "/opt/local/bin",
    "/run/current-system/sw/bin",
    "/run/wrappers/bin",
];

const MAX_PROGRAM_BYTES: u64 = 256 * 1024 * 1024;
/// A path or key id longer than this cannot be shown whole, so it is refused.
const MAX_SHOWN_CHARS: usize = 1024;

const WRITTEN_OUT_KEY: &str = "user.signingkey holds the public key itself (as 1Password sets it up). Sandboxed sessions need the path of a key file, so it cannot be used here";

/// Text the confirmation can show whole and as it is.
fn shown(what: &str, value: &str) -> Result<(), String> {
    if value.chars().count() > MAX_SHOWN_CHARS {
        return Err(format!("Fail-closed: the {what} is too long to show"));
    }
    let reorders_or_hides = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    if value.chars().any(reorders_or_hides) {
        return Err(format!(
            "Fail-closed: the {what} holds control or invisible characters"
        ));
    }
    Ok(())
}

fn expand_home(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

/// `path` as the file system names it, or as written when nothing is there.
fn real_or_written(path: &Path) -> PathBuf {
    canonicalize_plain(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Folders above a signing program or key must not let another account replace
/// it. A group may write one only if it is in `trusted_gids`; a sticky folder
/// (`/tmp`) keeps each entry its owner's.
#[cfg(unix)]
fn check_folders_above(path: &Path, trusted_gids: &[u32]) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: geteuid takes no arguments and cannot fail.
    let me = unsafe { libc::geteuid() };
    for dir in path.ancestors().skip(1) {
        let meta = std::fs::metadata(dir).map_err(|e| {
            format!(
                "Fail-closed: cannot look at the folder '{}': {e}",
                dir.display()
            )
        })?;
        if meta.uid() != 0 && meta.uid() != me {
            return Err(format!(
                "Fail-closed: the folder '{}' belongs to another account",
                dir.display()
            ));
        }
        let mode = meta.mode();
        let sticky = mode & 0o1000 != 0;
        if !sticky && mode & 0o002 != 0 {
            return Err(format!(
                "Fail-closed: anyone on this computer can write the folder '{}'",
                dir.display()
            ));
        }
        if !sticky && mode & 0o020 != 0 && !trusted_gids.contains(&meta.gid()) {
            return Err(format!(
                "Fail-closed: a group that is not an administrator group can write the folder '{}'",
                dir.display()
            ));
        }
    }
    Ok(())
}

/// Groups whose members can already act as an administrator, or hold only the
/// person.
#[cfg(unix)]
fn trusted_gids() -> Vec<u32> {
    let mut gids = vec![0];
    if cfg!(target_os = "macos") {
        // `admin`, which owns Homebrew's folders and `/Applications`.
        gids.push(80);
    } else {
        // SAFETY: neither call takes arguments or can fail.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        if uid == gid {
            gids.push(gid);
        }
    }
    gids
}

/// `program`, already resolved, is a program only its owner or `root` can change.
fn check_program_file(program: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(program).map_err(|e| {
        format!(
            "Fail-closed: signing program '{}' is missing or inaccessible: {e}",
            program.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "Fail-closed: signing program '{}' is not a file",
            program.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: geteuid takes no arguments and cannot fail.
        let me = unsafe { libc::geteuid() };
        if meta.mode() & 0o111 == 0 || meta.mode() & 0o022 != 0 {
            return Err(format!(
                "Fail-closed: signing program '{}' is not executable, or others can write it",
                program.display()
            ));
        }
        if meta.uid() != 0 && meta.uid() != me {
            return Err(format!(
                "Fail-closed: signing program '{}' belongs to another account",
                program.display()
            ));
        }
        // A second name for the file is a second place to change it from.
        if meta.uid() != 0 && meta.nlink() > 1 {
            return Err(format!(
                "Fail-closed: signing program '{}' has more than one name on disk",
                program.display()
            ));
        }
        check_folders_above(program, &trusted_gids())?;
    }
    Ok(())
}

fn digest_of(program: &Path) -> Result<String, String> {
    let unreadable = |e: std::io::Error| {
        format!(
            "Fail-closed: cannot read signing program '{}': {e}",
            program.display()
        )
    };
    let mut file = std::fs::File::open(program)
        .map_err(unreadable)?
        .take(MAX_PROGRAM_BYTES + 1);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(unreadable)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    if total > MAX_PROGRAM_BYTES {
        return Err(format!(
            "Fail-closed: signing program '{}' is too large to check",
            program.display()
        ));
    }
    Ok(waylode_protocol::canonical::hex_encode(&hasher.finalize()))
}

/// A program in a repository is one the repository, or an agent working in it,
/// put there. Homebrew's own checkout is not such a repository.
fn refuse_repository_program(program: &Path, prefixes: &[&str]) -> Result<(), String> {
    let inside_dot_git = program
        .components()
        .any(|part| matches!(part, Component::Normal(name) if name == ".git"));
    let repository = program.parent().and_then(resolve_git_toplevel);
    let in_checkout = repository.is_some_and(|top| {
        !prefixes
            .iter()
            .any(|prefix| real_or_written(Path::new(prefix)) == top)
    });
    if inside_dot_git || in_checkout {
        return Err(format!(
            "Fail-closed: signing program '{}' must not reside inside a Git repository",
            program.display()
        ));
    }
    Ok(())
}

/// Checks what the person chose and returns it as it will be saved and shown:
/// the program's and key file's real paths, and the program's digest.
pub fn pin_profile(profile: &HostSigningProfile) -> Result<HostSigningProfile, String> {
    pin_profile_in(profile, HOMEBREW_PREFIXES)
}

fn pin_profile_in(
    profile: &HostSigningProfile,
    prefixes: &[&str],
) -> Result<HostSigningProfile, String> {
    let written = profile
        .program
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if written.is_empty() {
        return Err("Fail-closed: give the signing program's full path".to_owned());
    }
    let written = expand_home(written);
    if !written.is_absolute() {
        return Err(format!(
            "Fail-closed: the signing program's path must be a full path: {}",
            written.display()
        ));
    }
    let program = canonicalize_plain(&written).map_err(|e| {
        format!(
            "Fail-closed: signing program '{}' is missing or inaccessible: {e}",
            written.display()
        )
    })?;
    let program_text = program
        .to_str()
        .ok_or_else(|| "Fail-closed: signing program path is not valid UTF-8".to_owned())?
        .to_owned();
    shown("signing program path", &program_text)?;
    refuse_repository_program(&program, prefixes)?;
    check_program_file(&program)?;

    let key = profile.signing_key.trim();
    let signing_key = match profile.format {
        SigningFormat::Ssh => {
            if ["key::", "ssh-", "ecdsa-", "sk-"]
                .iter()
                .any(|start| key.starts_with(start))
            {
                return Err(format!("Fail-closed: {WRITTEN_OUT_KEY}"));
            }
            shown("key file path", key)?;
            let written = expand_home(key);
            if !written.is_absolute() {
                return Err("Fail-closed: give the SSH key file's full path".to_owned());
            }
            let file = canonicalize_plain(&written).map_err(|e| {
                format!(
                    "Fail-closed: host SSH signing key '{}' does not exist: {e}",
                    written.display()
                )
            })?;
            if !file.is_file() {
                return Err(format!(
                    "Fail-closed: host SSH signing key '{}' is not a file",
                    file.display()
                ));
            }
            let file = file
                .to_str()
                .ok_or_else(|| "Fail-closed: key file path is not valid UTF-8".to_owned())?;
            shown("key file path", file)?;
            file.to_owned()
        }
        SigningFormat::OpenPgp => {
            shown("key id", key)?;
            if key.starts_with('-') {
                return Err("Fail-closed: the key id must not start with '-'".to_owned());
            }
            if key.contains("PRIVATE KEY") {
                return Err("Fail-closed: give a key id, not a key".to_owned());
            }
            key.to_owned()
        }
    };

    Ok(HostSigningProfile {
        format: profile.format,
        signing_key,
        program_sha256: Some(digest_of(&program)?),
        program: Some(program_text),
    })
}

/// The program and key of a confirmed profile, if they are still what the
/// person confirmed. Run before a session and again before every signature.
pub fn verify_pinned(profile: &HostSigningProfile) -> Result<(PathBuf, String), String> {
    let (Some(program), Some(pinned)) = (&profile.program, &profile.program_sha256) else {
        return Err("Fail-closed: the signing program and key are not confirmed".to_owned());
    };
    let program = PathBuf::from(program);
    let now = canonicalize_plain(&program).map_err(|e| {
        format!(
            "Fail-closed: signing program '{}' is no longer there, as after a package update that moves it: {e}",
            program.display()
        )
    })?;
    if now != program {
        return Err(format!(
            "Fail-closed: signing program '{}' now leads to '{}'",
            program.display(),
            now.display()
        ));
    }
    check_program_file(&program)?;
    if digest_of(&program)? != *pinned {
        return Err(format!(
            "Fail-closed: signing program '{}' changed since it was confirmed, as it does after a system or package update",
            program.display()
        ));
    }
    if profile.format == SigningFormat::Ssh {
        let key = Path::new(&profile.signing_key);
        if canonicalize_plain(key).ok().as_deref() != Some(key) || !key.is_file() {
            return Err(format!(
                "Fail-closed: SSH signing key '{}' is missing or now leads elsewhere",
                key.display()
            ));
        }
    }
    Ok((program, profile.signing_key.clone()))
}

/// The folders that sandboxed sessions may write whatever the policy says.
pub fn temp_roots() -> Vec<PathBuf> {
    [
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ]
    .iter()
    .map(PathBuf::from)
    .chain([std::env::temp_dir()])
    .collect()
}

/// Refuses, before it is confirmed, a program or key in a temporary folder:
/// every sandboxed session may write those.
pub fn refuse_temporary(profile: &HostSigningProfile) -> Result<(), String> {
    let mut temporary = temp_roots();
    temporary.extend(temp_roots().iter().map(|root| real_or_written(root)));
    let program = profile.program.as_deref();
    let key = (profile.format == SigningFormat::Ssh).then_some(profile.signing_key.as_str());
    for path in program.into_iter().chain(key) {
        let real = real_or_written(&expand_home(path.trim()));
        if temporary.iter().any(|root| real.starts_with(root)) {
            return Err(format!(
                "Fail-closed: '{}' is in a temporary folder, which sandboxed sessions can write",
                real.display()
            ));
        }
    }
    Ok(())
}

/// Every folder the session started from `spec` can write.
pub fn session_write_roots(spec: &IsolationSpawnSpec, saved: &IsolationPolicy) -> Vec<PathBuf> {
    let mut roots = temp_roots();
    if let Some(repo) = &spec.repo_root {
        let repo = PathBuf::from(repo);
        roots.extend(resolve_git_toplevel(&repo));
        roots.push(repo);
    }
    roots.extend(spec.git_common_dir.iter().map(PathBuf::from));
    roots.extend(
        spec.allow_write
            .iter()
            .chain(&saved.writable_roots)
            .map(|root| expand_home(root)),
    );
    roots
}

/// Refuses `profile` for a session that can write what signing relies on.
pub fn refuse_writable(
    profile: &HostSigningProfile,
    write_roots: &[PathBuf],
    policy_file: Option<&Path>,
) -> Result<(), String> {
    refuse_writable_in(profile, write_roots, policy_file, HOMEBREW_PREFIXES)
}

fn refuse_writable_in(
    profile: &HostSigningProfile,
    write_roots: &[PathBuf],
    policy_file: Option<&Path>,
    prefixes: &[&str],
) -> Result<(), String> {
    let mut held: Vec<(&str, PathBuf)> = Vec::new();
    if let Some(program) = &profile.program {
        let program = PathBuf::from(program);
        for prefix in prefixes {
            let prefix = real_or_written(Path::new(prefix));
            if program.starts_with(&prefix) {
                held.push(("the folder the signing program is installed in", prefix));
            }
        }
        held.push(("the signing program", program));
    }
    match profile.format {
        SigningFormat::Ssh => {
            held.push(("the signing key", PathBuf::from(&profile.signing_key)));
        }
        SigningFormat::OpenPgp => {
            let gnupg = std::env::var_os("GNUPGHOME")
                .filter(|v| !v.is_empty())
                .map_or_else(|| expand_home("~/.gnupg"), PathBuf::from);
            held.push(("gpg's own folder", real_or_written(&gnupg)));
        }
    }
    if let Some(file) = policy_file {
        held.push(("Waylode's isolation settings", real_or_written(file)));
    }
    for root in write_roots {
        let root = real_or_written(root);
        for (what, path) in &held {
            if path.starts_with(&root) || root.starts_with(path) {
                return Err(format!(
                    "Fail-closed: this session can write '{}', which reaches {what} ('{}')",
                    root.display(),
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

/// What a session that asks to sign gets.
pub enum SessionSigning {
    Ready(HostSigner),
    /// Signing is off: the session commits unsigned.
    Off,
    /// Signing is on and this session cannot sign, and why: a commit that needs
    /// a signature fails there instead of coming out unsigned.
    Unusable(String),
}

/// Judged by the saved policy alone: what a session is started with names
/// neither the program nor the key.
pub fn session_signing(
    spec: &IsolationSpawnSpec,
    saved: Result<IsolationPolicy, String>,
    policy_file: Option<&Path>,
) -> SessionSigning {
    let saved = match saved {
        Ok(saved) => saved,
        Err(why) => return SessionSigning::Unusable(why),
    };
    if !saved.scoped_git_signing {
        return SessionSigning::Off;
    }
    let profile = match &saved.host_signing_profile {
        Some(profile) if profile.program_sha256.is_some() => profile,
        _ => {
            return SessionSigning::Unusable(
                "commit signing is on, but no program and key are confirmed".to_owned(),
            )
        }
    };
    let roots = session_write_roots(spec, &saved);
    refuse_writable(profile, &roots, policy_file)
        .and_then(|()| HostSigner::from_policy(profile))
        .map_or_else(SessionSigning::Unusable, SessionSigning::Ready)
}

/// [`session_signing`] by the policy saved on this computer.
pub fn saved_session_signing(spec: &IsolationSpawnSpec) -> SessionSigning {
    let policy_file = crate::path_layout::config_dir().map(|dir| dir.join("isolation-policy.json"));
    session_signing(
        spec,
        crate::isolation::effective::effective_isolation_policy(),
        policy_file.as_deref(),
    )
}

/// What a session that cannot sign says, at its start and again when a commit
/// there needs a signature.
pub fn session_notice(why: &str) -> String {
    let why: String = why
        .trim_start_matches("Fail-closed: ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    format!(
        "Waylode: this session cannot sign: {why}. Commits that need a signature fail here. Confirm the program and key in Settings → Agents → Commit signing."
    )
}

/// What the person confirms: the program's full path, the key and the format.
pub fn confirmation_message(profile: &HostSigningProfile) -> String {
    let key = match (profile.format, profile.signing_key.as_str()) {
        (SigningFormat::OpenPgp, "") => "gpg's default key".to_owned(),
        (SigningFormat::OpenPgp, id) => id.to_owned(),
        (SigningFormat::Ssh, path) => format!("the key file {path}"),
    };
    format!(
        "Sessions in Waylode's sandbox will be able to have commits and tags signed with your key. The signature is made outside the sandbox.\n\nProgram: {}\nKey: {key}\nFormat: {}\n\nOnly continue if this is the program and key you sign with.",
        profile.program.as_deref().unwrap_or_default(),
        profile.format.as_str()
    )
}

/// What the person's global git settings say about signing, to fill the form
/// they confirm. No repository's settings are read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitSigningSettings {
    pub format: String,
    pub signing_key: String,
    pub program: String,
    /// Why these cannot be confirmed as they stand.
    pub problem: Option<String>,
}

pub fn read_git_signing_settings() -> Result<GitSigningSettings, String> {
    read_signing_settings(&["--global"], SEARCH_DIRS)
}

fn read_signing_settings(
    scope: &[&str],
    search_dirs: &[&str],
) -> Result<GitSigningSettings, String> {
    let get = |name: &str| -> Result<Option<String>, String> {
        let mut args = vec!["config"];
        args.extend_from_slice(scope);
        args.extend(["--no-includes", "--get", name]);
        let run = crate::engine::git_cli::git_global_observed_with_env(
            &args,
            Duration::from_secs(5),
            &mut (),
            &[("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_TERMINAL_PROMPT", "0")],
        )
        .map_err(|e| format!("could not read git's settings: {}", e.message()))?;
        // 1 is git's answer for a setting that is not there.
        if !run.success && run.status_code != 1 {
            return Err(format!(
                "could not read git's settings: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ));
        }
        let value = String::from_utf8_lossy(&run.stdout).trim().to_owned();
        Ok(Some(value).filter(|value| run.success && !value.is_empty()))
    };

    let format = get("gpg.format")?.unwrap_or_else(|| "openpgp".to_owned());
    let mut problem = None;
    let (program_name, configured) = match format.as_str() {
        "openpgp" => ("gpg", get("gpg.openpgp.program")?.or(get("gpg.program")?)),
        "ssh" => ("ssh-keygen", get("gpg.ssh.program")?),
        other => {
            problem = Some(format!(
                "Sandboxed sessions sign with openpgp or ssh. Your git settings ask for {other}, which they cannot use."
            ));
            ("", None)
        }
    };

    let mut signing_key = get("user.signingkey")?.unwrap_or_default();
    let written_out = ["key::", "ssh-", "ecdsa-", "sk-"]
        .iter()
        .any(|start| signing_key.starts_with(start));
    if written_out {
        signing_key.clear();
        problem.get_or_insert_with(|| format!("{WRITTEN_OUT_KEY}."));
    } else if shown("key", &signing_key).is_err() || signing_key.contains("PRIVATE KEY") {
        signing_key.clear();
        problem.get_or_insert_with(|| {
            "user.signingkey holds a key rather than a key id or a key file's path, so it is not shown."
                .to_owned()
        });
    }

    let name = configured.unwrap_or_else(|| program_name.to_owned());
    let written = if name.contains(['/', '\\']) {
        Some(expand_home(&name))
    } else {
        search_dirs
            .iter()
            .map(|dir| Path::new(dir).join(&name))
            .find(|candidate| !name.is_empty() && candidate.is_file())
    };
    let program = written.map_or_else(String::new, |path| {
        real_or_written(&path).to_string_lossy().into_owned()
    });

    if problem.is_none() {
        let format = SigningFormat::parse(&format).unwrap_or(SigningFormat::OpenPgp);
        problem = pin_profile(&HostSigningProfile {
            format,
            signing_key: signing_key.clone(),
            program: Some(program.clone()),
            program_sha256: None,
        })
        .err()
        .map(|why| why.trim_start_matches("Fail-closed: ").to_owned());
    }
    Ok(GitSigningSettings {
        format,
        signing_key,
        program,
        problem,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A made-up key id, in two parts so that a secret scan does not take it for one.
    const TEST_KEY_ID: &str = concat!("ABCDEF12", "34567890");

    fn mode(path: &Path, bits: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    }

    fn program(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        mode(path, 0o755);
    }

    fn openpgp(path: &Path) -> HostSigningProfile {
        HostSigningProfile {
            format: SigningFormat::OpenPgp,
            signing_key: TEST_KEY_ID.to_owned(),
            program: Some(path.to_string_lossy().into_owned()),
            program_sha256: None,
        }
    }

    fn root() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = canonicalize_plain(tmp.path()).unwrap();
        (tmp, root)
    }

    /// Homebrew's layout: a link in `bin` to a version folder in `Cellar`, and
    /// on Apple silicon the prefix is itself a Git checkout.
    fn brew(root: &Path, checkout: bool) -> (PathBuf, PathBuf) {
        let prefix = root.join("brew");
        let real = prefix.join("Cellar/gnupg/2.5.0/bin/gpg");
        program(&real, "exit 0");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::os::unix::fs::symlink(&real, prefix.join("bin/gpg")).unwrap();
        if checkout {
            std::fs::create_dir_all(prefix.join(".git")).unwrap();
        }
        (prefix, real)
    }

    #[test]
    fn a_homebrew_gpg_is_pinned_to_the_file_its_link_leads_to() {
        for checkout in [true, false] {
            let (_tmp, root) = root();
            let (prefix, real) = brew(&root, checkout);
            let pinned = pin_profile_in(
                &openpgp(&prefix.join("bin/gpg")),
                &[prefix.to_str().unwrap()],
            )
            .unwrap();
            assert_eq!(pinned.program.as_deref(), real.to_str(), "{checkout}");
            assert_eq!(verify_pinned(&pinned).unwrap().0, real);
        }
    }

    #[test]
    fn a_program_in_any_other_checkout_is_refused() {
        let (_tmp, root) = root();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        program(&repo.join("tools/gpg"), "exit 0");
        let refused = pin_profile(&openpgp(&repo.join("tools/gpg"))).unwrap_err();
        assert!(refused.contains("Git repository"), "{refused}");

        // A link from outside does not hide where the program is.
        std::os::unix::fs::symlink(repo.join("tools/gpg"), root.join("gpg")).unwrap();
        assert!(pin_profile(&openpgp(&root.join("gpg"))).is_err());
    }

    #[test]
    fn a_program_that_is_swapped_after_the_confirmation_is_not_run() {
        let (_tmp, root) = root();
        let gpg = root.join("bin/gpg");
        program(&gpg, "exit 0");
        let pinned = pin_profile(&openpgp(&gpg)).unwrap();

        program(&gpg, "exit 1");
        assert!(verify_pinned(&pinned)
            .unwrap_err()
            .contains("changed since"));

        std::fs::remove_file(&gpg).unwrap();
        program(&root.join("other"), "exit 0");
        std::os::unix::fs::symlink(root.join("other"), &gpg).unwrap();
        assert!(verify_pinned(&pinned).unwrap_err().contains("now leads to"));
    }

    #[test]
    fn a_folder_replaced_by_a_link_after_the_confirmation_is_noticed() {
        let (_tmp, root) = root();
        let gpg = root.join("bin/gpg");
        program(&gpg, "exit 0");
        let pinned = pin_profile(&openpgp(&gpg)).unwrap();

        std::fs::rename(root.join("bin"), root.join("moved")).unwrap();
        std::os::unix::fs::symlink(root.join("moved"), root.join("bin")).unwrap();
        assert!(verify_pinned(&pinned).unwrap_err().contains("now leads to"));
    }

    #[test]
    fn a_profile_nobody_confirmed_does_not_sign() {
        let (_tmp, root) = root();
        let gpg = root.join("gpg");
        program(&gpg, "exit 0");
        assert!(verify_pinned(&openpgp(&gpg))
            .unwrap_err()
            .contains("not confirmed"));
    }

    #[test]
    fn a_program_others_can_change_is_refused() {
        use std::os::unix::fs::MetadataExt as _;
        let (_tmp, root) = root();
        let gpg = root.join("bin/gpg");
        program(&gpg, "exit 0");

        for bits in [0o775, 0o757, 0o644] {
            mode(&gpg, bits);
            assert!(pin_profile(&openpgp(&gpg)).is_err(), "{bits:o}");
        }
        mode(&gpg, 0o755);
        std::fs::hard_link(&gpg, root.join("second-name")).unwrap();
        assert!(pin_profile(&openpgp(&gpg)).is_err());
        std::fs::remove_file(root.join("second-name")).unwrap();

        mode(&root.join("bin"), 0o777);
        assert!(pin_profile(&openpgp(&gpg)).is_err());

        mode(&root.join("bin"), 0o775);
        let gid = std::fs::metadata(root.join("bin")).unwrap().gid();
        assert!(check_folders_above(&gpg, &[gid, 0, 80]).is_ok());
        if gid != 0 {
            let refused = check_folders_above(&gpg, &[0]).unwrap_err();
            assert!(refused.contains("group"), "{refused}");
        }
    }

    #[test]
    fn a_session_that_can_write_the_program_or_what_it_relies_on_does_not_sign() {
        let (_tmp, root) = root();
        let (prefix, _) = brew(&root, true);
        let prefixes = [prefix.to_str().unwrap()];
        let pinned = pin_profile_in(&openpgp(&prefix.join("bin/gpg")), &prefixes).unwrap();
        let policy_file = root.join("config/isolation-policy.json");
        let check =
            |roots: &[PathBuf]| refuse_writable_in(&pinned, roots, Some(&policy_file), &prefixes);

        check(&[root.join("worktree")]).unwrap();
        for writable in [
            prefix.clone(),
            // Not the program's folder, but the one its libraries load from.
            prefix.join("opt"),
            prefix.join("Cellar/gnupg/2.5.0/bin"),
            root.join("config"),
            root.clone(),
        ] {
            assert!(
                check(std::slice::from_ref(&writable)).is_err(),
                "{writable:?}"
            );
        }

        // A writable folder named by a link is the folder it leads to.
        std::os::unix::fs::symlink(&prefix, root.join("alias")).unwrap();
        assert!(check(&[root.join("alias")]).is_err());
    }

    #[test]
    fn a_program_or_key_in_a_temporary_folder_is_not_offered_for_confirmation() {
        let (_tmp, root) = root();
        assert!(refuse_temporary(&openpgp(&root.join("gpg"))).is_err());
        let ssh = HostSigningProfile {
            format: SigningFormat::Ssh,
            signing_key: "/tmp/id".to_owned(),
            program: Some("/usr/bin/ssh-keygen".to_owned()),
            program_sha256: None,
        };
        assert!(refuse_temporary(&ssh).is_err());
        assert!(refuse_temporary(&openpgp(Path::new("/usr/bin/gpg"))).is_ok());
    }

    #[test]
    fn the_worktree_and_the_temporary_folders_count_as_writable() {
        let (_tmp, root) = root();
        let spec: IsolationSpawnSpec = serde_json::from_value(serde_json::json!({
            "posture": "contained",
            "owner": "waylode_seatbelt",
            "repo_root": root.join("worktree"),
            "allow_write": [root.join("extra")],
        }))
        .unwrap();
        let saved = IsolationPolicy {
            writable_roots: vec![root.join("shared").to_string_lossy().into_owned()],
            ..IsolationPolicy::default()
        };
        let roots = session_write_roots(&spec, &saved);
        for expected in [
            root.join("worktree"),
            root.join("extra"),
            root.join("shared"),
            PathBuf::from("/private/tmp"),
            PathBuf::from("/private/var/folders"),
        ] {
            assert!(roots.contains(&expected), "{expected:?}");
        }
    }

    /// A session outside every folder that holds the program and key below.
    fn session(repo: &str) -> IsolationSpawnSpec {
        serde_json::from_value(serde_json::json!({
            "posture": "contained",
            "owner": "waylode_seatbelt",
            "repo_root": repo,
        }))
        .unwrap()
    }

    fn signing_with_system_files() -> IsolationPolicy {
        let profile = pin_profile(&HostSigningProfile {
            format: SigningFormat::Ssh,
            signing_key: "/etc/hosts".to_owned(),
            program: Some("/usr/bin/true".to_owned()),
            program_sha256: None,
        })
        .unwrap();
        IsolationPolicy {
            scoped_git_signing: true,
            host_signing_profile: Some(profile),
            ..IsolationPolicy::default()
        }
    }

    #[test]
    fn a_session_signs_only_when_the_saved_policy_holds_a_confirmed_profile() {
        let spec = session("/srv/work");
        let ready = signing_with_system_files();
        assert!(matches!(
            session_signing(&spec, Ok(ready.clone()), None),
            SessionSigning::Ready(_)
        ));

        let off = IsolationPolicy {
            scoped_git_signing: false,
            ..ready.clone()
        };
        let none = IsolationPolicy {
            host_signing_profile: None,
            ..ready.clone()
        };
        let mut unconfirmed = ready.clone();
        unconfirmed
            .host_signing_profile
            .as_mut()
            .unwrap()
            .program_sha256 = None;
        assert!(matches!(
            session_signing(&spec, Ok(off), None),
            SessionSigning::Off
        ));
        for on_without_a_program_and_key in [none, unconfirmed] {
            let SessionSigning::Unusable(why) =
                session_signing(&spec, Ok(on_without_a_program_and_key), None)
            else {
                panic!("signing is on: the session must not commit unsigned");
            };
            assert!(why.contains("no program and key are confirmed"), "{why}");
        }
        assert!(matches!(
            session_signing(&spec, Err("unreadable".to_owned()), None),
            SessionSigning::Unusable(_)
        ));
        // A session that can write the program's folder.
        let program = ready.host_signing_profile.as_ref().unwrap().program.clone();
        let folder = Path::new(&program.unwrap()).parent().unwrap().to_owned();
        assert!(matches!(
            session_signing(&session(folder.to_str().unwrap()), Ok(ready), None),
            SessionSigning::Unusable(_)
        ));
    }

    #[test]
    fn the_notice_says_why_and_where_to_go() {
        let notice = session_notice("Fail-closed: gone\x1b]0;x\x07");
        assert!(notice.contains("cannot sign: gone]0;x. Commits that need a signature fail"));
        assert!(notice.contains("Settings → Agents → Commit signing"));
        assert!(!notice.contains(['\x1b', '\x07']));
    }

    #[test]
    fn a_key_that_is_written_out_is_refused_and_not_repeated() {
        let (_tmp, root) = root();
        let ssh = root.join("ssh-keygen");
        program(&ssh, "exit 0");
        let written = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLE";
        let refused = pin_profile(&HostSigningProfile {
            format: SigningFormat::Ssh,
            signing_key: written.to_owned(),
            program: Some(ssh.to_string_lossy().into_owned()),
            program_sha256: None,
        })
        .unwrap_err();
        assert!(!refused.contains("AAAAC3"), "{refused}");
    }

    #[test]
    fn the_form_is_filled_from_one_config_file_and_nothing_it_includes() {
        let (_tmp, root) = root();
        program(&root.join("bin/gpg"), "exit 0");
        let included = root.join("included");
        std::fs::write(&included, "[gpg]\n\tformat = ssh\n").unwrap();
        let config = root.join("gitconfig");
        std::fs::write(
            &config,
            format!(
                "[user]\n\tsigningkey = ABC123\n[include]\n\tpath = {}\n",
                included.display()
            ),
        )
        .unwrap();
        let dirs = [root.join("bin").to_string_lossy().into_owned()];
        let read =
            read_signing_settings(&["--file", config.to_str().unwrap()], &[dirs[0].as_str()])
                .unwrap();
        assert_eq!(
            read,
            GitSigningSettings {
                format: "openpgp".to_owned(),
                signing_key: "ABC123".to_owned(),
                program: root.join("bin/gpg").to_string_lossy().into_owned(),
                problem: None,
            }
        );
    }

    #[test]
    fn x509_and_a_written_out_key_are_named_as_problems() {
        let (_tmp, root) = root();
        let config = root.join("gitconfig");
        let read = |body: &str| {
            std::fs::write(&config, body).unwrap();
            read_signing_settings(&["--file", config.to_str().unwrap()], &[]).unwrap()
        };
        let x509 = read("[gpg]\n\tformat = x509\n");
        assert!(x509.problem.unwrap().contains("x509"));
        let literal = read("[gpg]\n\tformat = ssh\n[user]\n\tsigningkey = key::ssh-ed25519 AAAA\n");
        assert_eq!(literal.signing_key, "");
        let problem = literal.problem.unwrap();
        assert!(
            problem.contains("user.signingkey holds the public key itself"),
            "{problem}"
        );
        assert!(!problem.contains("AAAA"), "{problem}");
    }

    #[test]
    fn a_path_that_would_read_as_another_is_refused() {
        for hidden in ['\u{202e}', '\u{200b}', '\n'] {
            assert!(shown("path", &format!("/usr/bin/{hidden}gpg")).is_err());
        }
    }

    #[test]
    fn the_confirmation_names_the_program_the_key_and_the_format_whole() {
        let long = format!("/opt/{}/gpg", "deep/".repeat(40));
        let message = confirmation_message(&openpgp(Path::new(&long)));
        assert!(message.contains(&format!("Program: {long}\n")), "{message}");
        assert!(
            message.contains(&format!("Key: {TEST_KEY_ID}\n")),
            "{message}"
        );
        assert!(message.contains("Format: openpgp\n"), "{message}");
    }
}
