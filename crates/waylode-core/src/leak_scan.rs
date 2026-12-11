pub mod staged {
    use std::path::Path;

    use crate::ipc_error::CommandError;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum Policy {
        #[default]
        Enforce,
        HumanOverride,
    }

    pub fn guard_commit(
        repo: &Path,
        pathspec: &[String],
        policy: Policy,
    ) -> Result<(), CommandError> {
        if let Some(h) = crate::host::leak_scan_hooks() {
            return (h.guard_commit)(repo, pathspec, policy);
        }
        Ok(())
    }
}

pub mod range {
    use std::path::Path;

    use crate::ipc_error::CommandError;

    #[derive(Debug, Clone, Copy)]
    pub enum PushRefs<'a> {
        Branch(Option<&'a str>),
        Tag(&'a str),
    }

    pub fn guard_push(
        repo: &Path,
        remote: Option<&str>,
        refs: PushRefs<'_>,
        policy: super::staged::Policy,
    ) -> Result<(), CommandError> {
        if let Some(h) = crate::host::leak_scan_hooks() {
            return (h.guard_push)(repo, remote, refs, policy);
        }
        Ok(())
    }
}
