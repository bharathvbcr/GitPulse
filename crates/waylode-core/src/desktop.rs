pub mod instance {
    use std::time::Duration;

    pub const OP_RECORD_DEADLINE: Duration = crate::host::DEFAULT_OP_RECORD_DEADLINE;

    #[derive(Debug, Clone)]
    pub enum Request {
        RecordGitOp {
            id: String,
            cwd: String,
            command: String,
            session_id: Option<String>,
        },
        RecordTurnCheckpoint {
            cwd: String,
            session_id: Option<String>,
            turn_id: Option<String>,
        },
    }
}
