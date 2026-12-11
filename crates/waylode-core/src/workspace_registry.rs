use crate::host::WorkspaceRegistrySync;
use crate::ipc_error::CommandError;

pub fn sync_open_tabs(
    repo_path: &str,
    open_repos: &[String],
) -> Result<WorkspaceRegistrySync, CommandError> {
    if let Some(h) = crate::host::devmap_host_hooks() {
        return (h.sync_open_tabs)(repo_path, open_repos);
    }
    Ok(WorkspaceRegistrySync::default())
}
