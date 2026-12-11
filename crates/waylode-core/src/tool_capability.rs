use crate::tool_install::ExternalTool;

pub fn resolve_cached<F>(_tool: ExternalTool, probe: F) -> Result<String, String>
where
    F: Fn() -> Result<String, String>,
{
    if let Some(h) = crate::host::devmap_host_hooks() {
        return (h.resolve_cached)(&probe);
    }
    probe()
}
