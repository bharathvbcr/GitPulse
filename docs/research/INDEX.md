# Waylode Research Study Registry

Canonical index of Waylode research studies under `docs/research/` and their
compile-time Cargo feature + runtime environment guard contracts wired through
`src-tauri/src/engine/research_runtime/`.

Frozen and preregistered study files are never renamed or modified in place.
The historical `009-` filename prefix collision is disambiguated canonically as
`009a` and `009b` below; all new studies must use a unique numeric prefix
(enforced by `scripts/research-index-contract.test.ts`).

| Canonical ID | Study File | Status | Cargo Feature | Runtime Env Guard | Hook Boundary |
| --- | --- | --- | --- | --- | --- |
| `007` | `007-automatic-compare-and-merge-patch-fusion.md` | `iterate` | `research-patch-fusion` | `WAYLODE_RESEARCH_PATCH_FUSION=1` | `BestOfNCoordinator::comparison_matrix` (`best_of_n.compare`) |
| `008` | `008-watchdog-and-collision-push.md` | `iterate` | `research-watchdog` | `WAYLODE_RESEARCH_WATCHDOG=1` (optional `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH=1`) | `CampaignDagSupervisor::start_node`, `campaigns/commands.rs`, `wayloded` (`campaign.node_started`, `campaign.supervisor_tick`, `daemon.cycle`) |
| `009a` | `009-semantic-collision-prediction.md` | `iterate` | `research-semantic-collision` | `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` | `agent_bus::scan_parallel_agent_radar`, `agent_bus::evaluate_launch_preflight` (`agent_bus.radar`, `agent_bus.preflight`) |
| `009b` | `009-speculative-merge-train-config-governor-quarantine.md` | `iterate` | `research-speculative-train` | `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1` | `LandQueue` speculative lookahead & train workers (`land_queue.speculative_lookahead`, `land_queue.speculative_train`) |
| `010` | `010-task-aware-routing-and-fanout.md` | `iterate` | `research-task-routing` | `WAYLODE_RESEARCH_TASK_ROUTING=1` | `BestOfNCoordinator::create_race`, `CampaignDagSupervisor::ready_nodes`, `mcp::a2a` provider-class resolution (`best_of_n.start`, `campaign.ready_nodes`, `a2a.provider_class`) |
| `011` | `011-read-only-watchdog-detection.md` | `record` | none (every build) | none | `agent_bus::watchdog::read_status` and the ledger's command rows, read by `waylode_watchdog_status` only |

`011` is a decision record, not a study: it moved the read-only part of `008` to
the default build. What `008` writes, posts, pauses or pushes keeps its gates.

## Multi-Study Soak Runs

Build with `--features research-all` (or individual `research-*` features) and
set the desired `WAYLODE_RESEARCH_*=1` environment variables. All active hooks
append deterministic JSONL trial records to
`<git-common-dir>/gitpulse/research-soak/trials.jsonl` without mutating working
trees or Git refs.
