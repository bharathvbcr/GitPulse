<!-- AUTO-GENERATED FILE. DO NOT EDIT DIRECTLY. -->
<!-- Source: src-tauri/src/mcp/tool_input_schemas.snapshot.json via scripts/generate-reference-docs.mjs -->
<!-- Regenerate with: bun run docs:generate -->

# MCP Tools Reference

Canonical inventory of **86 MCP tools** (**74** `waylode_*` and **12** `devmap_*`) generated directly from `src-tauri/src/mcp/tool_input_schemas.snapshot.json`.

## Summary

| Namespace | Count |
| --- | ---: |
| `waylode_*` | 74 |
| `devmap_*` | 12 |
| **Total** | **86** |

## Categories

| Category | Tools |
| --- | ---: |
| [DevMap & Code Intelligence](#devmap-code-intelligence) | 19 |
| [Repository Intelligence, Git & Ledger](#repository-intelligence-git-ledger) | 8 |
| [Worktrees, Branches, Stacks & PRs](#worktrees-branches-stacks-prs) | 16 |
| [Sessions, Claims & Multi-Agent Coordination](#sessions-claims-multi-agent-coordination) | 18 |
| [Tasks, Proposals, Campaigns & Checkpoints](#tasks-proposals-campaigns-checkpoints) | 12 |
| [Terminals, Commands & Builds](#terminals-commands-builds) | 9 |
| [Host, Runtime & Utilities](#host-runtime-utilities) | 4 |

## DevMap & Code Intelligence

| Tool | Required Parameters | Optional Parameters | Schema Constraints |
| --- | --- | --- | --- |
| `devmap_affected_tests` | `repo_path`: string, `targets`: string[] | `budget`: integer, `depth`: integer, `min_confidence`: number | strict object; bounded: `budget`, `depth`, `min_confidence`, `repo_path`, `targets` |
| `devmap_ask_evidence` | `query`: string, `repo_path`: string | `budget`: integer, `languages`: string[], `min_confidence`: number, `paths`: string[] | strict object; bounded: `budget`, `languages`, `min_confidence`, `paths`, `query`, `repo_path` |
| `devmap_clones` | `repo_path`: string | `budget`: integer | strict object; bounded: `budget`, `repo_path` |
| `devmap_dead_symbols` | `repo_path`: string | `budget`: integer | strict object; bounded: `budget`, `repo_path` |
| `devmap_dependencies` | `repo_path`: string, `target`: string | `budget`: integer, `min_confidence`: number, `min_rung`: string | strict object; bounded: `budget`, `min_confidence`, `min_rung`, `repo_path`, `target` |
| `devmap_explore` | `query`: string, `repo_path`: string | `budget`: integer, `depth`: integer, `kind`: string, `kinds`: string[], `language`: string, `languages`: string[], `limit`: integer, `min_confidence`: number, `path`: string, `paths`: string[] | strict object; bounded: `budget`, `depth`, `kind`, `kinds`, `language`, `languages`, `limit`, `min_confidence`, `path`, `paths`, `query`, `repo_path` |
| `devmap_impact` | `repo_path`: string, `target`: string | `budget`: integer, `depth`: integer, `min_confidence`: number, `min_rung`: string | strict object; bounded: `budget`, `depth`, `min_confidence`, `min_rung`, `repo_path`, `target` |
| `devmap_neighbors` | `repo_path`: string, `targets`: string[] | `budget`: integer, `depth`: integer, `min_confidence`: number | strict object; bounded: `budget`, `depth`, `min_confidence`, `repo_path`, `targets` |
| `devmap_preview` | `content`: string, `file`: string, `repo_path`: string | `budget`: integer | strict object; bounded: `budget`, `content`, `file`, `repo_path` |
| `devmap_search` | `query`: string, `repo_path`: string | `budget`: integer, `kind`: string, `kinds`: string[], `language`: string, `languages`: string[], `path`: string, `paths`: string[] | strict object; bounded: `budget`, `kind`, `kinds`, `language`, `languages`, `path`, `paths`, `query`, `repo_path` |
| `devmap_status` | `repo_path`: string | — | strict object; bounded: `repo_path` |
| `devmap_trace` | `from`: string, `repo_path`: string, `to`: string | `budget`: integer, `depth`: integer, `min_confidence`: number, `min_rung`: string | strict object; bounded: `budget`, `depth`, `from`, `min_confidence`, `min_rung`, `repo_path`, `to` |
| `waylode_codeintel_blast` | `repo_path`: string | `at`: string, `depth`: integer, `since`: string | strict object; bounded: `at`, `depth`, `repo_path`, `since` |
| `waylode_codeintel_dead_symbols` | `repo_path`: string | `budget`: integer | strict object; bounded: `budget`, `repo_path` |
| `waylode_codeintel_dependencies` | `file_path`: string, `repo_path`: string | `budget`: integer | strict object; bounded: `budget`, `file_path`, `repo_path` |
| `waylode_codeintel_impact` | `repo_path`: string, `target`: string | `budget`: integer | strict object; bounded: `budget`, `repo_path`, `target` |
| `waylode_codeintel_search` | `query`: string, `repo_path`: string | `budget`: integer | strict object; bounded: `budget`, `query`, `repo_path` |
| `waylode_codeintel_suspects` | `repo_path`: string, `since`: string, `symptom`: string | `depth`: integer | strict object; bounded: `depth`, `repo_path`, `since`, `symptom` |
| `waylode_codeintel_trace` | `from`: string, `repo_path`: string, `to`: string | `budget`: integer | strict object; bounded: `budget`, `from`, `repo_path`, `to` |

## Repository Intelligence, Git & Ledger

| Tool | Required Parameters | Optional Parameters | Schema Constraints |
| --- | --- | --- | --- |
| `waylode_active_changes` | `repo_path`: string | `limit`: integer, `worktree_path`: string | strict object; bounded: `limit`, `repo_path`, `worktree_path` |
| `waylode_change_context` | `repo_path`: string | `worktree_path`: string | strict object; bounded: `repo_path`, `worktree_path` |
| `waylode_collision_risk` | `repo_path`: string | `path`: string | strict object; bounded: `path`, `repo_path` |
| `waylode_insights` | `repo_path`: string | — | strict object; bounded: `repo_path` |
| `waylode_landed` | `commit`: string, `repo_path`: string | `base`: string | strict object; bounded: `base`, `commit`, `repo_path` |
| `waylode_ledger_events` | `repo_path`: string | `action`: string, `after_ref`: string, `cursor`: integer, `limit`: integer, `object`: string, `order`: string("asc"\|"desc"), `session_id`: string, `since_ts`: string, `task_id`: string, `worktree_path`: string | strict object; bounded: `action`, `after_ref`, `cursor`, `limit`, `object`, `order`, `repo_path`, `session_id`, `since_ts`, `task_id`, `worktree_path` |
| `waylode_provenance` | `commit_sha`: string, `repo_path`: string | `base_branch`: string | strict object; bounded: `base_branch`, `commit_sha`, `repo_path` |
| `waylode_status` | `repo_path`: string | — | strict object; bounded: `repo_path` |

## Worktrees, Branches, Stacks & PRs

| Tool | Required Parameters | Optional Parameters | Schema Constraints |
| --- | --- | --- | --- |
| `waylode_merge_conflicts` | `repo_path`: string | — | strict object; bounded: `repo_path` |
| `waylode_stack_info` | `repo_path`: string | `branch`: string | strict object; bounded: `branch`, `repo_path` |
| `waylode_stack_restack` | `branch`: string, `onto`: string, `repo_path`: string | `fork_point`: string | strict object; bounded: `branch`, `fork_point`, `onto`, `repo_path` |
| `waylode_worktree_claim` | `agent_id`: string, `branch`: string, `repo_path`: string | `claimed_files`: string[], `claimed_symbols`: string[], `sparse_cone`: string[], `worktree_path`: string | strict object; bounded: `agent_id`, `branch`, `claimed_files`, `claimed_symbols`, `repo_path`, `sparse_cone`, `worktree_path` |
| `waylode_worktree_commit` | `message`: string, `repo_path`: string | `allow_secrets`: boolean, `amend`: boolean, `paths`: string[], `stage_all`: boolean, `worktree_path`: string | strict object; bounded: `message`, `paths`, `repo_path`, `worktree_path` |
| `waylode_worktree_create` | `branch`: string, `repo_path`: string | `base`: string, `execute_command`: string, `layout`: string("lane"\|"sibling"), `share_cache`: boolean, `sparse_paths`: string[], `zero_copy`: boolean | strict object; bounded: `base`, `branch`, `execute_command`, `layout`, `repo_path`, `sparse_paths` |
| `waylode_worktree_inbox` | `repo_path`: string | `agent_id`: string, `limit`: integer, `since_seq`: integer, `thread_key`: string | strict object; bounded: `agent_id`, `limit`, `repo_path`, `since_seq`, `thread_key` |
| `waylode_worktree_isolate` | `repo_path`: string, `worktree_path`: string | `cache_directories`: string[], `zero_copy`: boolean | strict object; bounded: `cache_directories`, `repo_path`, `worktree_path` |
| `waylode_worktree_merge` | `repo_path`: string, `source_branch`: string | `commit_message`: string, `remove_worktree`: boolean, `squash`: boolean, `target_branch`: string | strict object; bounded: `commit_message`, `repo_path`, `source_branch`, `target_branch` |
| `waylode_worktree_merge_batch` | `lanes`: object[], `repo_path`: string | `remove_worktrees`: boolean, `target_branch`: string | strict object; bounded: `lanes`, `repo_path`, `target_branch` |
| `waylode_worktree_overlay_sync` | `repo_path`: string | `worktree_path`: string | strict object; bounded: `repo_path`, `worktree_path` |
| `waylode_worktree_prune` | `repo_path`: string | `branch`: string, `dry_run`: boolean, `force`: boolean, `reap_processes`: boolean | strict object; bounded: `branch`, `repo_path` |
| `waylode_worktree_radar` | `repo_path`: string | — | strict object; bounded: `repo_path` |
| `waylode_worktree_release` | `agent_id`: string, `repo_path`: string | — | strict object; bounded: `agent_id`, `repo_path` |
| `waylode_worktree_send_message` | `body`: string, `from_agent`: string, `repo_path`: string | `branch`: string, `kind`: string, `thread_key`: string, `to_agent`: string | strict object; bounded: `body`, `branch`, `from_agent`, `kind`, `repo_path`, `thread_key`, `to_agent` |
| `waylode_worktree_switch` | `branch`: string, `repo_path`: string | `base`: string, `create_if_missing`: boolean | strict object; bounded: `base`, `branch`, `repo_path` |

## Sessions, Claims & Multi-Agent Coordination

| Tool | Required Parameters | Optional Parameters | Schema Constraints |
| --- | --- | --- | --- |
| `waylode_agent_deregister` | `peer_id`: string, `repo_path`: string | `release_lane`: boolean | strict object; bounded: `peer_id`, `repo_path` |
| `waylode_agent_handoff` | `repo_path`: string | `acceptance`: string[], `acceptance_criteria`: string[], `action`: string("offer"\|"accept"\|"decline"\|"progress"\|"complete"\|"fail"\|"block"\|"cancel"\|"list"), `actor_peer`: string, `base_commit`: string, `branch`: string, `evidence`: string[], `files`: string[], `force_ignored`: boolean, `from_peer`: string, `handoff_id`: string, `head_commit`: string, `include_uncommitted`: boolean, `notes`: string, `peer`: string, `result_summary`: string, `status`: string, `steps`: string[], `summary`: string, `symbols`: string[], `task_id`: string, `title`: string, `to_peer`: string, `transfer_claims`: boolean, `verification_commands`: string[], `worktree_path`: string | strict object; bounded: `acceptance`, `acceptance_criteria`, `action`, `actor_peer`, `base_commit`, `branch`, `evidence`, `files`, `from_peer`, `handoff_id`, `head_commit`, `notes`, `peer`, `repo_path`, `result_summary`, `status`, `steps`, `summary`, `symbols`, `task_id`, `title`, `to_peer`, `verification_commands`, `worktree_path` |
| `waylode_agent_inbox` | `for_peer`: string, `repo_path`: string | `ack`: boolean, `include_broadcasts`: boolean, `limit`: integer, `provider_session_id`: string, `since_mailbox_ms`: integer, `since_seq`: integer, `thread_key`: string | strict object; bounded: `for_peer`, `limit`, `provider_session_id`, `repo_path`, `since_mailbox_ms`, `since_seq`, `thread_key` |
| `waylode_agent_peek` | `for_peer`: string, `repo_path`: string | `include_broadcasts`: boolean, `limit`: integer, `provider_session_id`: string, `since_mailbox_ms`: integer, `since_seq`: integer, `thread_key`: string | strict object; bounded: `for_peer`, `limit`, `provider_session_id`, `repo_path`, `since_mailbox_ms`, `since_seq`, `thread_key` |
| `waylode_agent_peers` | `repo_path`: string | `include_exited`: boolean, `provider`: string("claude"\|"agy"\|"antigravity"\|"codex"\|"cursor"), `skill`: string, `split`: string("mine") | strict object; bounded: `provider`, `repo_path`, `skill`, `split` |
| `waylode_agent_register` | `repo_path`: string | `availability`: string, `branch`: string, `capabilities`: string[], `claimed_files`: string[], `claimed_symbols`: string[], `current_task_id`: string, `current_task_summary`: string, `model`: string, `peer_id`: string, `pid`: integer, `provider`: string("claude"\|"agy"\|"antigravity"\|"codex"\|"cursor"), `provider_session_id`: string, `role`: string, `run_id`: string, `skills`: string[], `status_note`: string, `surface`: string("terminal"\|"managed"\|"external_cli"\|"ide"), `terminal_session_id`: string, `wake_mode`: string("boundary"\|"auto"), `workspace_paths`: string[] | strict object; bounded: `availability`, `branch`, `capabilities`, `claimed_files`, `claimed_symbols`, `current_task_id`, `current_task_summary`, `model`, `peer_id`, `pid`, `provider`, `provider_session_id`, `repo_path`, `role`, `run_id`, `skills`, `status_note`, `surface`, `terminal_session_id`, `wake_mode`, `workspace_paths` |
| `waylode_agent_result` | `from_peer`: string, `handoff_id`: string, `repo_path`: string, `status`: string("done"\|"blocked"\|"failed"\|"cancelled"), `summary`: string | `branch`: string, `evidence`: string[], `head_oid`: string | strict object; bounded: `branch`, `evidence`, `from_peer`, `handoff_id`, `head_oid`, `repo_path`, `status`, `summary` |
| `waylode_agent_send` | `body`: string, `from_peer`: string, `repo_path`: string | `handoff_id`: string, `hop`: integer, `in_reply_to`: string, `kind`: string, `max_hops`: integer, `msg_id`: string, `thread_key`: string, `to_peer`: string, `to_peers`: string[] | strict object; bounded: `body`, `from_peer`, `handoff_id`, `hop`, `in_reply_to`, `kind`, `max_hops`, `msg_id`, `repo_path`, `thread_key`, `to_peer`, `to_peers` |
| `waylode_agent_status` | `repo_path`: string | `for_peer`: string, `msg_id`: string, `thread_key`: string | strict object; bounded: `for_peer`, `msg_id`, `repo_path`, `thread_key` |
| `waylode_agent_wait` | `for_peer`: string, `repo_path`: string | `ack`: boolean, `from_peer`: string, `include_broadcasts`: boolean, `kinds`: string[], `limit`: integer, `provider_session_id`: string, `reply_to`: string, `since_mailbox_ms`: integer, `since_seq`: integer, `thread_key`: string, `timeout_ms`: integer | strict object; bounded: `for_peer`, `from_peer`, `kinds`, `limit`, `provider_session_id`, `reply_to`, `repo_path`, `since_mailbox_ms`, `since_seq`, `thread_key`, `timeout_ms` |
| `waylode_claim_transfer` | `from_peer`: string, `repo_path`: string, `to_peer`: string | `files`: string[], `symbols`: string[], `worktree_path`: string | strict object; bounded: `files`, `from_peer`, `repo_path`, `symbols`, `to_peer`, `worktree_path` |
| `waylode_inbox_answer` | `body`: string, `from_agent`: string, `repo_path`: string, `thread_key`: string | — | strict object; bounded: `body`, `from_agent`, `repo_path`, `thread_key` |
| `waylode_inbox_post` | `body`: string, `from_agent`: string, `repo_path`: string, `thread_key`: string | `branch`: string, `kind`: string, `title`: string, `to_agent`: string | strict object; bounded: `body`, `branch`, `from_agent`, `kind`, `repo_path`, `thread_key`, `title`, `to_agent` |
| `waylode_inbox_read` | `repo_path`: string | `agent_id`: string, `include_messages`: boolean, `kind`: string, `limit`: integer, `peer`: string, `status`: string, `thread_key`: string, `unread_only`: boolean | strict object; bounded: `agent_id`, `kind`, `limit`, `peer`, `repo_path`, `status`, `thread_key` |
| `waylode_inbox_withdraw` | `from_agent`: string, `reason`: string, `repo_path`: string, `thread_key`: string | — | strict object; bounded: `from_agent`, `reason`, `repo_path`, `thread_key` |
| `waylode_kickoff_agent` | `from_agent`: string, `repo_path`: string, `task_id`: string, `to_agent`: string | `branch`: string, `claimed_files`: string[], `claimed_symbols`: string[], `instructions`: string, `isolate_worktree`: boolean, `permission_mode`: string("edit"\|"auto_review"\|"preapproved"\|"ask"\|"inspect"), `provider`: string("claude"\|"agy"\|"codex"), `spawn`: string("terminal"\|"managed") | strict object; bounded: `branch`, `claimed_files`, `claimed_symbols`, `from_agent`, `instructions`, `permission_mode`, `provider`, `repo_path`, `spawn`, `task_id`, `to_agent` |
| `waylode_session_teardown` | `repo_path`: string | `caller_session_id`: string, `caller_token`: string, `dry_run`: boolean, `force_busy`: boolean, `mode`: string("single"\|"idle_repo_sessions"), `peer_id`: string, `release_lane`: boolean, `run_id`: string, `terminal_session_id`: string | strict object; bounded: `caller_session_id`, `caller_token`, `mode`, `peer_id`, `repo_path`, `run_id`, `terminal_session_id` |
| `waylode_sessions` | `repo_path`: string | `limit`: integer | strict object; bounded: `limit`, `repo_path` |

## Tasks, Proposals, Campaigns & Checkpoints

| Tool | Required Parameters | Optional Parameters | Schema Constraints |
| --- | --- | --- | --- |
| `waylode_add_task` | `repo_path`: string, `title`: string | `acceptance_criteria`: string[], `description`: string, `due`: string, `expected_revision`: integer, `kind`: string, `labels`: string[], `logs`: string, `overwrite`: boolean, `owner`: string, `parent_task_id`: string, `planned_files`: string[], `priority`: integer, `repositories`: string[], `reviewed_related`: string[], `severity`: string("none"\|"low"\|"medium"\|"high"\|"critical"), `status`: string("backlog"\|"ready"\|"in_progress"\|"review"\|"done"), `subtasks`: string[], `task_id`: string | strict object; bounded: `acceptance_criteria`, `description`, `due`, `expected_revision`, `kind`, `labels`, `logs`, `owner`, `parent_task_id`, `planned_files`, `priority`, `repo_path`, `repositories`, `reviewed_related`, `severity`, `status`, `subtasks`, `task_id`, `title` |
| `waylode_campaign_audit` | `repo_path`: string | `limit`: integer, `since_seq`: integer | strict object; bounded: `limit`, `repo_path`, `since_seq` |
| `waylode_checkpoint_restore` | `repo_path`: string | `checkpoint_ref`: string, `force`: boolean, `list_op_snapshots`: boolean, `op_snapshot_ref`: string, `worktree_path`: string | strict object; bounded: `checkpoint_ref`, `op_snapshot_ref`, `repo_path`, `worktree_path` |
| `waylode_complete_task` | `repo_path`: string, `task_id`: string | `expected_revision`: integer, `request_id`: string, `status`: string("in_progress"\|"review"\|"done"), `summary`: string | strict object; bounded: `expected_revision`, `repo_path`, `request_id`, `status`, `summary`, `task_id` |
| `waylode_delete_task` | `reason`: string, `repo_path`: string, `task_id`: string | `even_if_running`: boolean, `expected_revision`: integer, `request_id`: string | strict object; bounded: `expected_revision`, `reason`, `repo_path`, `request_id`, `task_id` |
| `waylode_get_task` | `repo_path`: string, `task_id`: string | — | strict object; bounded: `repo_path`, `task_id` |
| `waylode_import_tasks` | `repo_path`: string | `replace`: boolean, `tasks_dir`: string | strict object; bounded: `repo_path`, `tasks_dir` |
| `waylode_land_proposals` | `action`: string("list"\|"read"\|"decide"\|"drop"), `repo_path`: string | `branch`: string, `candidate_tree_oid`: string, `held`: boolean, `include_blobs`: boolean, `origin`: string("human"\|"model"\|"cache"), `policy_allows_auto_land`: boolean, `ref_name`: string, `source_oid`: string, `verified_tree_oid`: string | strict object; bounded: `action`, `branch`, `candidate_tree_oid`, `origin`, `ref_name`, `repo_path`, `source_oid`, `verified_tree_oid` |
| `waylode_list_tasks` | `repo_path`: string | `archived`: boolean, `cursor`: string, `limit`: integer, `status`: string("backlog"\|"ready"\|"in_progress"\|"review"\|"done") | strict object; bounded: `cursor`, `limit`, `repo_path`, `status` |
| `waylode_merge_tasks` | `into_task_id`: string, `reason`: string, `repo_path`: string, `sources`: object[] | `even_if_running`: boolean, `into_expected_revision`: integer | strict object; bounded: `into_expected_revision`, `into_task_id`, `reason`, `repo_path`, `sources` |
| `waylode_task_view` | `repo_path`: string | `task_id`: string | strict object; bounded: `repo_path`, `task_id` |
| `waylode_turn_checkpoints` | `repo_path`: string | `against`: string, `id`: string, `limit`: integer | strict object; bounded: `against`, `id`, `limit`, `repo_path` |

## Terminals, Commands & Builds

| Tool | Required Parameters | Optional Parameters | Schema Constraints |
| --- | --- | --- | --- |
| `waylode_terminal_adopt_pool` | `pool_id`: string, `pool_token`: string, `repo_path`: string | `caller_session_id`: string, `caller_token`: string | strict object; bounded: `caller_session_id`, `caller_token`, `pool_id`, `pool_token`, `repo_path` |
| `waylode_terminal_close` | `child_session_id`: string, `repo_path`: string | `allow_repo_session`: boolean, `caller_session_id`: string, `caller_token`: string, `force_busy`: boolean | strict object; bounded: `caller_session_id`, `caller_token`, `child_session_id`, `repo_path` |
| `waylode_terminal_exec` | `command`: string, `repo_path`: string | `caller_session_id`: string, `caller_token`: string, `child_session_id`: string, `cwd`: string, `keep_open`: boolean, `max_lines`: integer, `pattern`: string, `split`: boolean, `timeout_ms`: integer, `title`: string | strict object; bounded: `caller_session_id`, `caller_token`, `child_session_id`, `command`, `cwd`, `max_lines`, `pattern`, `repo_path`, `timeout_ms`, `title` |
| `waylode_terminal_list` | `repo_path`: string | `caller_session_id`: string, `caller_token`: string, `include_repo_shells`: boolean, `label`: string | strict object; bounded: `caller_session_id`, `caller_token`, `label`, `repo_path` |
| `waylode_terminal_open_file` | `path`: string, `repo_path`: string | `caller_session_id`: string, `caller_token`: string, `column`: integer, `line`: integer | strict object; bounded: `caller_session_id`, `caller_token`, `column`, `line`, `path`, `repo_path` |
| `waylode_terminal_read` | `child_session_id`: string, `repo_path`: string | `caller_session_id`: string, `caller_token`: string, `grep`: string, `last_command_only`: boolean, `max_lines`: integer, `offset_lines`: integer | strict object; bounded: `caller_session_id`, `caller_token`, `child_session_id`, `grep`, `max_lines`, `offset_lines`, `repo_path` |
| `waylode_terminal_send` | `child_session_id`: string, `repo_path`: string | `allow_raw_multiline`: boolean, `append_newline`: boolean, `caller_session_id`: string, `caller_token`: string, `if_idle`: boolean, `input`: string, `key`: string("ctrl+c"\|"ctrl+d"\|"enter"\|"escape"\|"tab"\|"shift+tab"\|"up"\|"down"\|"left"\|"right"), `submit`: boolean | strict object; bounded: `caller_session_id`, `caller_token`, `child_session_id`, `input`, `key`, `repo_path` |
| `waylode_terminal_spawn` | `repo_path`: string | `caller_session_id`: string, `caller_token`: string, `cols`: integer, `command`: string, `cwd`: string, `isolate_worktree`: boolean, `labels`: string[], `launcher`: string("shell"\|"claude"\|"agy"\|"codex"\|"manvi"\|"grok"), `mode`: string("inspect"\|"ask"\|"edit"\|"auto_review"\|"preapproved"), `model`: string, `name`: string, `outlive_parent`: boolean, `pool_id`: string, `prompt`: string, `resume_conversation_id`: string, `resume_row_id`: string, `rows`: integer, `settings`: string, `split`: boolean, `title`: string, `worktree_branch`: string | strict object; bounded: `caller_session_id`, `caller_token`, `cols`, `command`, `cwd`, `labels`, `launcher`, `mode`, `model`, `name`, `pool_id`, `prompt`, `repo_path`, `resume_conversation_id`, `resume_row_id`, `rows`, `settings`, `title`, `worktree_branch` |
| `waylode_terminal_wait` | `repo_path`: string | `caller_session_id`: string, `caller_token`: string, `child_session_id`: string, `child_session_ids`: string[], `mode`: string("any"\|"all"\|"ready"), `pattern`: string, `quiesce_ms`: integer, `since_seq`: integer, `timeout_ms`: integer, `wait_for_idle`: boolean, `wait_for_ready`: boolean | strict object; bounded: `caller_session_id`, `caller_token`, `child_session_id`, `child_session_ids`, `mode`, `pattern`, `quiesce_ms`, `repo_path`, `since_seq`, `timeout_ms` |

## Host, Runtime & Utilities

| Tool | Required Parameters | Optional Parameters | Schema Constraints |
| --- | --- | --- | --- |
| `waylode_awake_session` | `action`: string("start"\|"extend"\|"end") | `auto_agents`: boolean, `duration_secs`: integer, `repo_path`: string, `screen_awake`: boolean | strict object; bounded: `action`, `duration_secs`, `repo_path` |
| `waylode_awake_status` | — | `repo_path`: string | strict object; bounded: `repo_path` |
| `waylode_browser_open` | `repo_path`: string, `url`: string | — | strict object; bounded: `repo_path`, `url` |
| `waylode_host_load` | — | `repo_path`: string | strict object; bounded: `repo_path` |
