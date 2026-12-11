pub use crate::process_birth;

pub mod terminal_command {
    pub use crate::agent_mailbox::is_canonical_uuid;
}

pub mod agy_plugin {
    pub const AGY_GATING_LABEL_UNGATED: &str = "ungated";
    pub const AGY_IDLE_WAKE_LABEL_QUEUED: &str = "queued";
}

pub mod conversation {
    use std::path::PathBuf;

    pub fn antigravity_homes() -> Vec<PathBuf> {
        crate::host::workbench_hooks()
            .map(|h| (h.antigravity_homes)())
            .unwrap_or_default()
    }

    pub fn has_saved_transcript(provider: &str, session_id: &str) -> bool {
        crate::host::workbench_hooks()
            .is_some_and(|h| (h.has_saved_transcript)(provider, session_id))
    }
}

pub mod notifications {
    pub fn sync_graft_inbox_message(msg: &crate::engine::agent_bus::AgentBusMessage) {
        if let Some(h) = crate::host::workbench_hooks() {
            (h.sync_graft_inbox_message)(msg);
        }
    }
}
