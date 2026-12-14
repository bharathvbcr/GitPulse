//! 1Password references: a stored value of the form `op://vault/item/field` is
//! a pointer, resolved at launch by the 1Password command line tool, so the
//! vault holds no secret for it at all.
//!
//! The tool runs through the repository's process seam
//! ([`crate::engine::process::capture_command_with_env`]: a hard deadline,
//! capped output pipes, no inherited stdin), never through a shell, with the
//! reference as one argv element and `--no-newline` so the value is exactly the
//! field. Its stderr is read for a verdict and never repeated: it can quote the
//! reference's item path, which the person wrote and can see, but GitPulse does
//! not forward it.
//!
//! If `op` is not installed the launch is refused with
//! [`VaultError::OpNotInstalled`]. The literal reference is never injected in
//! its place: a process handed `op://...` as a password would fail confusingly
//! or, worse, send it somewhere.

use super::error::{Result, VaultError};
use crate::engine::process::{capture_command_with_env, find_external_tool_with, PathSource};
use std::time::Duration;
use zeroize::Zeroizing;

/// The longest one `op read` may take, whoever asks (a 1Password prompt can wait
/// on the person). A launch passes a shorter deadline.
pub const READ_DEADLINE: Duration = Duration::from_secs(30);
/// The longest value read back.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_REFERENCE_BYTES: usize = 512;

pub trait ReferenceResolver: Send + Sync {
    /// Reads the field `reference` names, within `deadline`.
    fn resolve(&self, reference: &str, deadline: Duration) -> Result<Zeroizing<String>>;
}

/// A reference as `op read` takes one: `op://` then non-empty path text with
/// no whitespace or control characters.
pub fn check_reference(reference: &str) -> Result<()> {
    let body = reference
        .strip_prefix("op://")
        .ok_or(VaultError::InvalidReference)?;
    let plain = !body.is_empty()
        && reference.len() <= MAX_REFERENCE_BYTES
        && !reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        && body.split('/').count() >= 2;
    if plain {
        Ok(())
    } else {
        Err(VaultError::InvalidReference)
    }
}

/// The 1Password CLI, located once.
pub struct OpCli {
    program: Option<String>,
}

impl OpCli {
    /// Looks for `op` on `PATH` and the directories a GUI launch lacks
    /// (Homebrew's), the way every other tool lookup in GitPulse does.
    pub fn discover() -> Self {
        let path_var = std::env::var_os("PATH");
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        Self {
            program: find_external_tool_with("op", path_var.as_deref(), home.as_deref()),
        }
    }

    /// `program` (an absolute path) as the tool, or none installed. For tests.
    pub fn with_program(program: Option<String>) -> Self {
        Self { program }
    }
}

impl ReferenceResolver for OpCli {
    fn resolve(&self, reference: &str, deadline: Duration) -> Result<Zeroizing<String>> {
        check_reference(reference)?;
        let program = self.program.as_deref().ok_or(VaultError::OpNotInstalled)?;
        let path_var = std::env::var_os("PATH");
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        let out = capture_command_with_env(
            program,
            &["read", "--no-newline", reference],
            None,
            deadline.min(READ_DEADLINE),
            &[],
            path_var.as_deref(),
            home.as_deref(),
            PathSource::Inherited,
        )
        .map_err(|_| VaultError::ReferenceFailed)?;
        if !out.success || out.stdout.len() > MAX_VALUE_BYTES {
            return Err(VaultError::ReferenceFailed);
        }
        let value = Zeroizing::new(
            String::from_utf8(out.stdout.clone()).map_err(|_| VaultError::ReferenceFailed)?,
        );
        // `CapturedOutput` owns a plain copy of the bytes; wipe it.
        let mut stdout = out.stdout;
        zeroize::Zeroize::zeroize(&mut stdout);
        Ok(value)
    }
}
