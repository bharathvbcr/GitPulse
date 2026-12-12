//! Sidecar budget pool RPC client (`work.budget.{register,status,record,release}`).
//!
//! All calls are gated on `HelloResult.ops` capability discovery so older `manvi`
//! binaries that predate budget pool RPCs degrade gracefully without crashing
//! the sidecar or blocking local workflows.

use std::time::Duration;

use super::protocol::{
    BudgetGroupStatus, BudgetRecordParams, BudgetRegisterParams, BudgetReleaseParams,
    BudgetStatusParams, OP_BUDGET_RECORD, OP_BUDGET_REGISTER, OP_BUDGET_RELEASE, OP_BUDGET_STATUS,
};
use super::sidecar::{self, HarnessError};

const BUDGET_RPC_TIMEOUT: Duration = Duration::from_secs(5);

fn sidecar_supports(op: &str) -> Result<bool, HarnessError> {
    let (_, hello) = sidecar::handshake()?;
    Ok(hello.supports_op(op))
}

/// Registers or updates a shared USD spend cap for `group_id` on `manvi serve`.
/// Returns `Ok(None)` when the installed `manvi` binary does not advertise
/// `work.budget.register`.
pub fn register(
    group_id: &str,
    max_budget_usd: f64,
) -> Result<Option<BudgetGroupStatus>, HarnessError> {
    if !sidecar_supports(OP_BUDGET_REGISTER)? {
        log::info!(
            target: "harness::budget",
            "installed manvi binary does not advertise {OP_BUDGET_REGISTER}; continuing with local budget tracking"
        );
        return Ok(None);
    }
    let params = serde_json::to_value(BudgetRegisterParams {
        group_id: group_id.to_owned(),
        max_budget_usd,
    })
    .map_err(|e| HarnessError::Protocol(format!("encode {OP_BUDGET_REGISTER}: {e}")))?;
    sidecar::call_typed::<BudgetGroupStatus>(OP_BUDGET_REGISTER, Some(params), BUDGET_RPC_TIMEOUT)
        .map(Some)
}

/// Queries the current spend and exhaustion status for `group_id`.
/// Returns `Ok(None)` when the installed `manvi` binary does not advertise
/// `work.budget.status`.
pub fn status(group_id: &str) -> Result<Option<BudgetGroupStatus>, HarnessError> {
    if !sidecar_supports(OP_BUDGET_STATUS)? {
        return Ok(None);
    }
    let params = serde_json::to_value(BudgetStatusParams {
        group_id: group_id.to_owned(),
    })
    .map_err(|e| HarnessError::Protocol(format!("encode {OP_BUDGET_STATUS}: {e}")))?;
    sidecar::call_typed::<BudgetGroupStatus>(OP_BUDGET_STATUS, Some(params), BUDGET_RPC_TIMEOUT)
        .map(Some)
}

/// Records `cost_usd` against `group_id`. When aggregate spend reaches
/// `max_budget_usd`, `manvi serve` marks `exhausted: true` and cancels all
/// active lanes attached to that group.
/// Returns `Ok(None)` when the installed `manvi` binary does not advertise
/// `work.budget.record`.
pub fn record(
    group_id: &str,
    run_id: Option<&str>,
    cost_usd: f64,
) -> Result<Option<BudgetGroupStatus>, HarnessError> {
    if !sidecar_supports(OP_BUDGET_RECORD)? {
        return Ok(None);
    }
    let params = serde_json::to_value(BudgetRecordParams {
        group_id: group_id.to_owned(),
        run_id: run_id.map(str::to_owned),
        cost_usd,
    })
    .map_err(|e| HarnessError::Protocol(format!("encode {OP_BUDGET_RECORD}: {e}")))?;
    sidecar::call_typed::<BudgetGroupStatus>(OP_BUDGET_RECORD, Some(params), BUDGET_RPC_TIMEOUT)
        .map(Some)
}

/// Releases `group_id` on `manvi serve` once its orchestrator completes or cancels.
/// Returns `Ok(false)` when the installed `manvi` binary does not advertise
/// `work.budget.release`.
pub fn release(group_id: &str) -> Result<bool, HarnessError> {
    if !sidecar_supports(OP_BUDGET_RELEASE)? {
        return Ok(false);
    }
    let params = serde_json::to_value(BudgetReleaseParams {
        group_id: group_id.to_owned(),
    })
    .map_err(|e| HarnessError::Protocol(format!("encode {OP_BUDGET_RELEASE}: {e}")))?;
    let _ = sidecar::call(OP_BUDGET_RELEASE, Some(params), BUDGET_RPC_TIMEOUT)?;
    Ok(true)
}
