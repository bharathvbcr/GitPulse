//! Where each answer type keeps its `Response`s, so one exit can stamp them all.
//!
//! `StoreQueryEngine::exit` writes the store's freshness verdict onto every
//! `Response` an answer holds. This is the only place that knows the shape of
//! each answer. There is deliberately no blanket impl: a method that returns a
//! new type through `exit` fails to compile until the type lists its parts.

use crate::evidence::EvidencePack;
use crate::model::{
    AffectedTestsReport, BlastRadius, CloneReport, CompletenessReport, ExploreReport, IndexState,
    LayeredImpact, LiteralReport, Neighbors, NeighborsReport, RecoveryAction, Response,
    SkeletonReport, SourceFreshness,
};

pub(super) trait StoreVerdict {
    fn stamp(&mut self, verdict: &SourceFreshness);
    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>);
}

fn stamp_completeness(report: &mut impl CompletenessReport, verdict: &SourceFreshness) {
    report.completeness_mut().source_freshness = verdict.clone();
}

fn apply_health(
    current_state: &mut IndexState,
    current_recovery: &mut Option<RecoveryAction>,
    state: IndexState,
    recovery: Option<&RecoveryAction>,
) {
    // Preserve an already-specific non-Ready state (e.g. Unbuilt from the
    // pre-query readiness gate) rather than overwriting it with Ready.
    if *current_state == IndexState::Ready || state != IndexState::Ready {
        *current_state = state;
        *current_recovery = if state.is_ready() {
            None
        } else {
            recovery.cloned().or_else(|| current_recovery.clone())
        };
    } else if current_state.is_ready() {
        *current_recovery = None;
    }
}

impl<T> StoreVerdict for Response<T> {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}

impl StoreVerdict for BlastRadius {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.layers.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        self.layers.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for Vec<Neighbors> {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        for neighbors in self {
            neighbors.callers.stamp(verdict);
            neighbors.callees.stamp(verdict);
        }
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        for neighbors in self {
            neighbors.callers.stamp_index_health(state, recovery);
            neighbors.callees.stamp_index_health(state, recovery);
        }
    }
}

impl StoreVerdict for LayeredImpact {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.edges.stamp(verdict);
        self.blast_radius.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        self.edges.stamp_index_health(state, recovery);
        self.blast_radius.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for ExploreReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.definitions.stamp(verdict);
        for definition in &mut self.definitions.items {
            definition.callers.stamp(verdict);
            definition.callees.stamp(verdict);
        }
        self.blast_radius.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.definitions.stamp_index_health(state, recovery);
        for definition in &mut self.definitions.items {
            definition.callers.stamp_index_health(state, recovery);
            definition.callees.stamp_index_health(state, recovery);
        }
        self.blast_radius.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for AffectedTestsReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
        self.tests.stamp(verdict);
        self.blast_radius.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.tests.stamp_index_health(state, recovery);
        self.blast_radius.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for CloneReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.groups.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.groups.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for crate::model::BloatReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
        self.oversized_symbols.stamp(verdict);
        self.god_files.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.oversized_symbols.stamp_index_health(state, recovery);
        self.god_files.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for crate::model::GraphIntelReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
        self.god_nodes.stamp(verdict);
        self.circular_imports.stamp(verdict);
        self.hotspots.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.god_nodes.stamp_index_health(state, recovery);
        self.circular_imports.stamp_index_health(state, recovery);
        self.hotspots.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for SkeletonReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}

impl StoreVerdict for crate::repo_map::RepoMapReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}

impl StoreVerdict for LiteralReport {
    fn stamp(&mut self, _verdict: &SourceFreshness) {}

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}

impl StoreVerdict for EvidencePack {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
        self.related_tests.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.related_tests.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for crate::model::PreviewReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
        self.broken_callers.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.broken_callers.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for crate::architecture::ArchitectureReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}

impl StoreVerdict for crate::model::DiagnosticsReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
        self.dead.stamp(verdict);
        self.clones.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.dead.stamp_index_health(state, recovery);
        self.clones.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for super::context_pack::ContextPackReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}

impl StoreVerdict for crate::overlay::SemanticConflictsReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        if !self.index_state.is_ready() {
            self.verified = false;
        }
    }
}

impl StoreVerdict for crate::merge_queue::MergeQueuePlanReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        self.source_freshness = verdict.clone();
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        if !self.index_state.is_ready() {
            self.verified = false;
        }
    }
}

impl StoreVerdict for NeighborsReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
        self.neighbors.stamp(verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
        self.neighbors.stamp_index_health(state, recovery);
    }
}

impl StoreVerdict for crate::arch_check::ArchCheckReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}

impl StoreVerdict for crate::diff_check::DiffCheckReport {
    fn stamp(&mut self, verdict: &SourceFreshness) {
        stamp_completeness(self, verdict);
    }

    fn stamp_index_health(&mut self, state: IndexState, recovery: Option<&RecoveryAction>) {
        apply_health(
            &mut self.index_state,
            &mut self.recovery_action,
            state,
            recovery,
        );
    }
}
