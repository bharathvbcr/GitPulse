//! `waylode open <path>` implementation.

#[cfg(feature = "gui")]
use std::ffi::OsString;
use std::io::Write;
#[cfg(any(feature = "gui", test))]
use std::path::{Path, PathBuf};

#[cfg(any(feature = "gui", test))]
fn resolve_open_target(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err("open path cannot be empty".into());
    }
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve current directory: {e}"))?
            .join(p)
    };
    let canon = abs
        .canonicalize()
        .map_err(|e| format!("cannot access {}: {e}", abs.display()))?;
    if !canon.is_dir() {
        return Err(format!("not a directory: {}", canon.display()));
    }
    Ok(canon)
}

#[cfg(feature = "gui")]
pub fn run(raw_path: &str) -> i32 {
    let target = match resolve_open_target(raw_path) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "waylode open: {err}");
            return 1;
        }
    };
    let target_str = target.to_string_lossy().into_owned();

    #[cfg(target_os = "macos")]
    if let Some(dir) = waylode_lib::tool_config::default_config_dir() {
        use waylode_lib::desktop::instance::{claim, Claim, Request, CLAIM_DEADLINE};
        if let Claim::Secondary(owner) = claim(&dir, CLAIM_DEADLINE) {
            let pid = owner.owner_pid();
            if let Err(err) = owner.forward(&Request::Open {
                paths: vec![target_str.clone()],
            }) {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "waylode open: failed to hand off to running Waylode ({pid}): {err}"
                );
                return 1;
            }
            return 0;
        }
    }

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "waylode open: cannot locate waylode executable: {err}"
            );
            return 1;
        }
    };
    match waylode_lib::procguard::spawn_detached(&exe, &[OsString::from(&target_str)]) {
        Ok(_pid) => 0,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "waylode open: failed to launch Waylode: {err}"
            );
            1
        }
    }
}

#[cfg(not(feature = "gui"))]
pub fn run(_raw_path: &str) -> i32 {
    let _ = writeln!(
        std::io::stderr().lock(),
        "waylode open: desktop GUI is not available in this headless build; use `waylode status`, `waylode doctor`, `waylode worktree`, or `waylode daemon --serve-stdio`."
    );
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_open_target_validates_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = resolve_open_target(dir.path().to_str().unwrap()).unwrap();
        assert_eq!(resolved, dir.path().canonicalize().unwrap());

        assert!(resolve_open_target("").is_err());
        assert!(resolve_open_target("/nonexistent/waylode/open/path").is_err());
    }
}
