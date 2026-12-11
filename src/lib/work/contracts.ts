/** Validate the fields Overview consumes at the IPC boundary. */
const MAX_RECORDS = 10_000;
const MAX_TEXT = 65_536;

function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("expected an object");
  return value as Record<string, unknown>;
}
function text(value: unknown): void {
  if (typeof value !== "string" || value.length > MAX_TEXT) throw new Error("invalid or oversized text");
}
function texts(value: unknown): void { list(value, text); }
function list(value: unknown, check: (item: unknown) => void): void {
  if (!Array.isArray(value)) throw new Error("expected a list");
  if (value.length > MAX_RECORDS) throw new Error(`response exceeds ${MAX_RECORDS} records`);
  for (const item of value) check(item);
}
function fields(value: unknown, names: readonly string[]): Record<string, unknown> {
  const item = record(value);
  for (const name of names) text(item[name]);
  return item;
}
function count(value: unknown): void {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw new Error("invalid count");
}
function nullableText(value: unknown): void { if (value != null) text(value); }
function flag(value: unknown): void { if (typeof value !== "boolean") throw new Error("invalid flag"); }

/** Throws only into the loader's per-source error channel. Never repairs data into a pass. */
export function validateWorkResponse(command: string, value: unknown): void {
  try {
    switch (command) {
      case "cmd_list_worktrees":
        list(value, entry => {
          const w = fields(entry, ["path", "name"]);
          if (!w.path) throw new Error("empty worktree path");
          nullableText(w.branch);
          flag(w.is_bare);
        });
        break;
      case "cmd_ledger_tail":
        list(value, entry => {
          const e = record(entry);
          count(e.id);
          nullableText(e.task_id); nullableText(e.worktree_path); nullableText(e.verdict_json);
        });
        break;
      case "cmd_task_view": {
        const v = record(value); flag(v.available); nullableText(v.error);
        list(v.leases, entry => {
          const l = fields(entry, ["task_id", "owner", "status"]);
          nullableText(l.agent); nullableText(l.expires_at); nullableText(l.expiry_error);
        });
        break;
      }
      case "cmd_github_context": {
        const v = record(value); flag(v.available); nullableText(v.error); nullableText(v.runs_error);
        if (v.prs_error != null) nullableText(v.prs_error);
        if (v.warnings != null) texts(v.warnings);
        list(v.pull_requests, entry => {
          const pr = fields(entry, ["title", "head_ref", "url", "ci_status", "review_decision"]);
          count(pr.number); flag(pr.is_draft);
        });
        list(v.workflow_runs, entry => {
          const run = fields(entry, ["name", "title", "head_branch", "status", "conclusion", "url", "created_at"]);
          count(run.id);
        });
        break;
      }
      case "cmd_grants_view": {
        const v = record(value); flag(v.available); nullableText(v.error);
        list(v.grants, entry => { fields(record(entry).scope, ["task_id"]); });
        break;
      }
      case "cmd_worktree_task": nullableText(value); break;
      case "cmd_task_scopes": list(value, entry => { fields(entry, ["id", "title"]); }); break;
      case "cmd_repo_operation": {
        if (value === null) break;
        const op = fields(value, ["kind"]);
        if (!["Merge", "SquashMerge", "Rebase", "RebaseApply", "ApplyMailbox", "CherryPick", "Revert", "Bisect"].includes(String(op.kind))) throw new Error("unknown operation kind");
        count(op.conflicted_total);
        for (const key of ["current_step", "total_steps"]) if (op[key] != null) count(op[key]);
        break;
      }
      case "cmd_collision_risk": {
        const risk = record(value); flag(risk.ok); flag(risk.truncated); text(risk.error);
        for (const name of ["overlapping_files", "worktrees_involved", "scanned_worktrees", "unscanned_worktrees", "failed_worktrees", "shared_worktree_files"]) count(risk[name]);
        flag(risk.sessions_ok); text(risk.sessions_error);
        list(risk.shared_worktrees, entry => {
          const shared = fields(entry, ["path"]);
          nullableText(shared.branch); flag(shared.scanned); flag(shared.truncated); texts(shared.files);
          list(shared.sessions, session => { const s = fields(session, ["kind"]); count(s.pid); });
        });
        list(risk.items, entry => {
          const item = fields(entry, ["path"]);
          list(item.worktrees, party => { const p = fields(party, ["path", "agent_kind"]); nullableText(p.branch); });
          if (item.entity != null) {
            const entity = fields(item.entity, ["path", "kind", "reason"]);
            const kind = String(entity.kind);
            if (!["shared_symbol", "contended_line", "duplicate_edit", "disjoint_symbols", "file_level"].includes(kind)) {
              throw new Error(`unknown entity kind: ${kind}`);
            }
            list(entity.shared_symbols ?? [], (name) => { if (typeof name !== "string") throw new Error("shared_symbols entry"); });
            list(entity.contended_lines ?? [], (range) => {
              if (!Array.isArray(range) || range.length !== 2) throw new Error("contended_lines entry");
              count(range[0]); count(range[1]);
            });
          }
        });
        if (risk.claims_error != null) text(risk.claims_error);
        if (risk.claims_total != null) count(risk.claims_total);
        if (risk.claims_truncated != null) flag(risk.claims_truncated);
        if (risk.file_claims != null) {
          list(risk.file_claims, (entry) => {
            const claim = fields(entry, ["source", "path", "worktree"]);
            if (claim.source !== "declared" && claim.source !== "observed") throw new Error(`unknown claim source: ${claim.source}`);
            nullableText(claim.session_id);
            nullableText(claim.run_id);
            nullableText(claim.cwd);
            count(claim.ts_ms);
          });
        }
        break;
      }
      case "cmd_collision_verdicts": {
        list(value, (entry) => {
          const entity = fields(entry, ["path", "kind", "reason"]);
          const kind = String(entity.kind);
          if (!["shared_symbol", "contended_line", "duplicate_edit", "disjoint_symbols", "file_level"].includes(kind)) {
            throw new Error(`unknown entity kind: ${kind}`);
          }
          list(entity.shared_symbols ?? [], (name) => { if (typeof name !== "string") throw new Error("shared_symbols entry"); });
          list(entity.contended_lines ?? [], (range) => {
            if (!Array.isArray(range) || range.length !== 2) throw new Error("contended_lines entry");
            count(range[0]); count(range[1]);
          });
        });
        break;
      }
    }
  } catch (error) {
    throw new Error(`${command}: invalid response (${error instanceof Error ? error.message : "unknown shape"})`);
  }
}
