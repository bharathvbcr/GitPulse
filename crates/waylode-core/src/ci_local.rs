use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiStepResult {
    pub name: String,
    pub command: String,
    pub status: String,
    pub detail: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiLocalReport {
    pub steps: Vec<CiStepResult>,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total_duration_ms: u64,
}

pub fn run_ci_local(scratch: &str) -> Result<CiLocalReport, CommandError> {
    if let Some(hook) = crate::host::ci_local_verifier() {
        return hook(scratch);
    }
    Err("local CI verifier is not registered in standalone waylode-core".into())
}

pub fn run_verdict(report: &CiLocalReport) -> &'static str {
    if report.failed > 0 || report.steps.is_empty() {
        "failed"
    } else {
        "passed"
    }
}
