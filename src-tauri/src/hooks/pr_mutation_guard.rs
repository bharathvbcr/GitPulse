//! Pull request mutation guard for `waylode-hook command-gate`.
//!
//! Unconditionally blocks `--admin` and `--force` branch-protection bypasses
//! and blocks raw shell `gh pr merge`, `gh pr close`, and `gh api` PR
//! mutations (including when an agent attempts to self-supply
//! `WAYLODE_PR_APPROVAL_RECEIPT` or `WAYLODE_PR_PLAN_HASH` environment
//! variables). All remote PR mutations must flow through
//! `waylode_pr_execute_plan`, which verifies a single-use human-approved
//! `ApprovalBroker` ticket.
//!
//! Pure string/token analysis with zero network, git, or socket calls so this
//! guard stays well within the `PreToolUse` hook wall-clock budget.

use super::{HookInput, HookOutput, HookSpecificOutput, PermissionDecision, PRE_TOOL_USE};

pub const APPROVAL_RECEIPT_ENV: &str = "WAYLODE_PR_APPROVAL_RECEIPT";
pub const PLAN_HASH_ENV: &str = "WAYLODE_PR_PLAN_HASH";

/// Evaluates a hook input and returns a Deny [`HookOutput`] if the command
/// attempts any raw `gh pr merge`, `gh pr close`, `gh api` PR mutation, or
/// `--admin` / `--force` bypass.
pub fn run(input: &HookInput) -> HookOutput {
    let cmd = input.command.trim();
    if cmd.is_empty() {
        return HookOutput::default();
    }
    match evaluate_command(cmd) {
        None => HookOutput::default(),
        Some(reason) => HookOutput {
            hook_specific_output: Some(HookSpecificOutput {
                hook_event_name: PRE_TOOL_USE.to_string(),
                permission_decision: Some(PermissionDecision::Deny),
                permission_decision_reason: Some(reason),
                additional_context: None,
            }),
            system_message: None,
        },
    }
}

/// Returns `true` when `output` is a hard `Deny` from this guard.
pub fn refuses(output: &HookOutput) -> bool {
    output
        .hook_specific_output
        .as_ref()
        .is_some_and(|s| s.permission_decision == Some(PermissionDecision::Deny))
}

fn evaluate_command(command: &str) -> Option<String> {
    evaluate_command_depth(command, 0)
}

const MAX_SUBSTITUTION_DEPTH: usize = 16;

fn evaluate_command_depth(command: &str, depth: usize) -> Option<String> {
    if depth > MAX_SUBSTITUTION_DEPTH {
        return None;
    }

    let segments = split_shell_segments(command);

    for segment in segments {
        let tokens = tokenize_segment(&segment);
        if tokens.is_empty() {
            continue;
        }
        if tokens[0] == "export" {
            for sub in extract_command_substitutions(&segment) {
                if let Some(reason) = evaluate_command_depth(&sub, depth + 1) {
                    return Some(reason);
                }
            }
            continue;
        }

        // Skip inline env assignments and wrappers (`env`, `command`, `exec`, `nohup`).
        // Forged `WAYLODE_PR_APPROVAL_RECEIPT` / `WAYLODE_PR_PLAN_HASH` assignments
        // are deliberately ignored — raw shell PR mutations are always blocked.
        let mut idx = 0usize;
        while idx < tokens.len() {
            let tok = tokens[idx].as_str();
            if parse_env_assignment(tok).is_some() {
                idx += 1;
                continue;
            }
            if matches!(tok, "env" | "command" | "exec" | "nohup") {
                idx += 1;
                continue;
            }
            break;
        }

        // Inspect command substitutions (`$(...)` and backticks) within this segment.
        for sub in extract_command_substitutions(&segment) {
            if let Some(reason) = evaluate_command_depth(&sub, depth + 1) {
                return Some(reason);
            }
        }

        if idx >= tokens.len() {
            continue;
        }

        let prog = program_basename(&tokens[idx]);
        if prog != "gh" {
            continue;
        }

        let Some(sub) = parse_gh_pr_mutation(&tokens[idx + 1..]) else {
            continue;
        };

        if sub.has_admin {
            return Some(
                "Blocked by Waylode PR mutation guard: `--admin` branch-protection bypass is forbidden. \
                 Use `waylode_pr_plan_dry_run` and `waylode_pr_execute_plan` with a human-approved \
                 ApprovalBroker ticket."
                    .to_string(),
            );
        }

        if sub.has_force {
            return Some(
                "Blocked by Waylode PR mutation guard: `--force` is forbidden for PR mutations. \
                 Use `waylode_pr_plan_dry_run` and `waylode_pr_execute_plan` with a human-approved \
                 ApprovalBroker ticket."
                    .to_string(),
            );
        }

        return Some(format!(
            "Blocked by Waylode PR mutation guard: raw shell `{}` is forbidden (forged \
             {APPROVAL_RECEIPT_ENV}/{PLAN_HASH_ENV} env vars are not accepted). \
             Generate a hash-pinned plan with `waylode_pr_plan_dry_run`, obtain a single-use \
             human approval via ApprovalBroker, and execute through `waylode_pr_execute_plan`.",
            sub.command_desc
        ));
    }

    // Also inspect command substitutions across the full command line so
    // substitutions containing unquoted shell separators (e.g. `$(a && gh ...)`)
    // cannot slip past segment splitting.
    for sub in extract_command_substitutions(command) {
        if let Some(reason) = evaluate_command_depth(&sub, depth + 1) {
            return Some(reason);
        }
    }

    None
}

struct GhPrMutation {
    command_desc: &'static str,
    has_admin: bool,
    has_force: bool,
}

fn parse_gh_pr_mutation(args: &[String]) -> Option<GhPrMutation> {
    let mut i = 0usize;
    // Skip global gh flags that precede `pr` or `api` (e.g. `-R owner/repo`, `--repo owner/repo`, `--hostname host`).
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "-R" || tok == "--repo" || tok == "--hostname" || tok == "-h" {
            i += 2;
            continue;
        }
        if tok.starts_with("--repo=")
            || tok.starts_with("--hostname=")
            || (tok.starts_with("-R") && tok.len() > 2)
        {
            i += 1;
            continue;
        }
        break;
    }
    if i >= args.len() {
        return None;
    }
    match args[i].as_str() {
        "pr" => {
            if i + 1 >= args.len() {
                return None;
            }
            let command_desc = match args[i + 1].as_str() {
                "merge" => "gh pr merge",
                "close" => "gh pr close",
                _ => return None,
            };
            let rest = &args[i + 2..];
            let has_admin = rest
                .iter()
                .any(|a| a == "--admin" || a.starts_with("--admin="));
            let has_force = rest
                .iter()
                .any(|a| a == "--force" || a.starts_with("--force="));
            Some(GhPrMutation {
                command_desc,
                has_admin,
                has_force,
            })
        }
        "api" => parse_gh_api_pr_mutation(&args[i + 1..]),
        _ => None,
    }
}

fn parse_gh_api_pr_mutation(args: &[String]) -> Option<GhPrMutation> {
    let mut endpoint: Option<&str> = None;
    let mut explicit_method: Option<&str> = None;
    let mut has_input = false;
    let mut has_body_field = false;
    let mut fields: Vec<&str> = Vec::new();
    let mut end_of_flags = false;

    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i].as_str();
        if !end_of_flags {
            if tok == "--" {
                end_of_flags = true;
                i += 1;
                continue;
            }
            if let Some((val, consumed)) =
                consume_gh_api_flag_value(args, i, Some("-X"), Some("--method"))
            {
                explicit_method = Some(val);
                i += 1 + consumed;
                continue;
            }
            if let Some((val, consumed)) =
                consume_gh_api_flag_value(args, i, Some("-f"), Some("--raw-field"))
            {
                has_body_field = true;
                fields.push(val);
                i += 1 + consumed;
                continue;
            }
            if let Some((val, consumed)) =
                consume_gh_api_flag_value(args, i, Some("-F"), Some("--field"))
            {
                has_body_field = true;
                fields.push(val);
                i += 1 + consumed;
                continue;
            }
            if let Some((_, consumed)) = consume_gh_api_flag_value(args, i, None, Some("--input")) {
                has_input = true;
                i += 1 + consumed;
                continue;
            }
            if let Some(consumed) = skip_gh_api_other_value_flag(args, i) {
                i += 1 + consumed;
                continue;
            }
            if tok.starts_with('-') && tok != "-" {
                i += 1;
                continue;
            }
        }
        if endpoint.is_none() {
            endpoint = Some(tok);
        }
        i += 1;
    }

    let endpoint = endpoint?;
    let segs = normalize_gh_api_endpoint_segments(endpoint);
    if segs.is_empty() {
        return None;
    }

    if is_graphql_endpoint(&segs) {
        if has_input
            || fields
                .iter()
                .any(|f| gh_api_field_is_graphql_pr_mutation(f))
        {
            return Some(GhPrMutation {
                command_desc: "gh api graphql",
                has_admin: false,
                has_force: false,
            });
        }
        return None;
    }

    if is_rest_pull_merge_endpoint(&segs) {
        return Some(GhPrMutation {
            command_desc: "gh api",
            has_admin: false,
            has_force: false,
        });
    }

    if is_rest_pull_item_endpoint(&segs) {
        let method = effective_gh_api_method(explicit_method, has_input || has_body_field);
        if !is_pr_write_http_method(&method) {
            return None;
        }
        if has_input || fields.iter().any(|f| gh_api_field_closes_pr(f)) {
            return Some(GhPrMutation {
                command_desc: "gh api",
                has_admin: false,
                has_force: false,
            });
        }
    }

    None
}

fn consume_gh_api_flag_value<'a>(
    args: &'a [String],
    i: usize,
    short_flag: Option<&str>,
    long_flag: Option<&str>,
) -> Option<(&'a str, usize)> {
    let tok = args[i].as_str();
    if let Some(sf) = short_flag {
        if tok == sf {
            return if i + 1 < args.len() {
                Some((args[i + 1].as_str(), 1))
            } else {
                Some(("", 0))
            };
        }
        if let Some(rest) = tok.strip_prefix(sf) {
            if let Some(val) = rest.strip_prefix('=') {
                return Some((val, 0));
            }
            if !rest.is_empty() {
                return Some((rest, 0));
            }
        }
    }
    if let Some(lf) = long_flag {
        if tok == lf {
            return if i + 1 < args.len() {
                Some((args[i + 1].as_str(), 1))
            } else {
                Some(("", 0))
            };
        }
        if let Some(rest) = tok.strip_prefix(lf) {
            if let Some(val) = rest.strip_prefix('=') {
                return Some((val, 0));
            }
        }
    }
    None
}

fn skip_gh_api_other_value_flag(args: &[String], i: usize) -> Option<usize> {
    let tok = args[i].as_str();
    for sf in ["-H", "-p", "-q", "-t", "-R"] {
        if tok == sf {
            return Some(usize::from(i + 1 < args.len()));
        }
        if tok.starts_with(sf) && tok.len() > sf.len() {
            return Some(0);
        }
    }
    for lf in [
        "--header",
        "--preview",
        "--jq",
        "--template",
        "--cache",
        "--hostname",
        "--repo",
    ] {
        if tok == lf {
            return Some(usize::from(i + 1 < args.len()));
        }
        if tok.strip_prefix(lf).is_some_and(|r| r.starts_with('=')) {
            return Some(0);
        }
    }
    None
}

fn normalize_gh_api_endpoint_segments(endpoint: &str) -> Vec<String> {
    let mut s = endpoint.trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        if let Some(scheme_end) = s.find("://") {
            let rest = &s[scheme_end + 3..];
            if let Some(slash) = rest.find('/') {
                s = &rest[slash..];
            } else {
                return Vec::new();
            }
        }
    }
    if let Some(idx) = s.find(['?', '#']) {
        s = &s[..idx];
    }
    s.to_ascii_lowercase()
        .split('/')
        .filter(|seg| !seg.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn is_graphql_endpoint(segs: &[String]) -> bool {
    segs.last().is_some_and(|s| s == "graphql")
}

fn is_rest_pull_merge_endpoint(segs: &[String]) -> bool {
    matches!(
        segs,
        [.., pulls, num, merge] if pulls == "pulls" && is_all_ascii_digits(num) && merge == "merge"
    )
}

fn is_rest_pull_item_endpoint(segs: &[String]) -> bool {
    matches!(
        segs,
        [.., pulls, num] if pulls == "pulls" && is_all_ascii_digits(num)
    )
}

fn is_all_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn effective_gh_api_method(explicit: Option<&str>, has_body: bool) -> String {
    if let Some(m) = explicit {
        return m.trim().to_ascii_uppercase();
    }
    if has_body {
        "POST".to_string()
    } else {
        "GET".to_string()
    }
}

fn is_pr_write_http_method(method: &str) -> bool {
    matches!(method, "PATCH" | "POST" | "PUT" | "DELETE")
}

fn gh_api_field_closes_pr(field: &str) -> bool {
    let Some((key, val)) = field.split_once('=') else {
        return false;
    };
    let key = key.trim();
    let val = val.trim();
    key.eq_ignore_ascii_case("state")
        && (val.eq_ignore_ascii_case("closed") || val.starts_with('@'))
}

fn gh_api_field_is_graphql_pr_mutation(field: &str) -> bool {
    if let Some((key, val)) = field.split_once('=') {
        if key.trim().eq_ignore_ascii_case("query") && val.trim().starts_with('@') {
            return true;
        }
    }
    let lower = field.to_ascii_lowercase();
    lower.contains("mergepullrequest")
        || lower.contains("closepullrequest")
        || lower.contains("enablepullrequestautomerge")
}

/// Extracts the inner text of unquoted or double-quoted `$(...)` and backtick
/// command substitutions.
fn extract_command_substitutions(command: &str) -> Vec<String> {
    let mut subs = Vec::new();
    let chars: Vec<char> = command.chars().collect();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut i = 0usize;

    while i < chars.len() {
        let r = chars[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if quote == Some('\'') {
            if r == '\'' {
                quote = None;
            }
            i += 1;
            continue;
        }
        if r == '\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if r == '\'' && quote.is_none() {
            quote = Some('\'');
            i += 1;
            continue;
        }
        if r == '"' {
            quote = if quote == Some('"') { None } else { Some('"') };
            i += 1;
            continue;
        }
        if r == '$' && i + 1 < chars.len() && chars[i + 1] == '(' {
            let start = i + 2;
            let mut depth = 1usize;
            let mut j = start;
            let mut sub_esc = false;
            let mut sub_quote: Option<char> = None;
            while j < chars.len() && depth > 0 {
                let c = chars[j];
                if sub_esc {
                    sub_esc = false;
                    j += 1;
                    continue;
                }
                if let Some(sq) = sub_quote {
                    if c == '\\' && sq == '"' {
                        sub_esc = true;
                    } else if c == sq {
                        sub_quote = None;
                    }
                    j += 1;
                    continue;
                }
                match c {
                    '\\' => sub_esc = true,
                    '\'' | '"' => sub_quote = Some(c),
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if depth == 0 {
                subs.push(chars[start..j - 1].iter().collect());
                i = j;
            } else {
                subs.push(chars[start..].iter().collect());
                break;
            }
            continue;
        }
        if r == '`' {
            let start = i + 1;
            let mut j = start;
            let mut sub_esc = false;
            while j < chars.len() {
                let c = chars[j];
                if sub_esc {
                    sub_esc = false;
                    j += 1;
                    continue;
                }
                if c == '\\' {
                    sub_esc = true;
                    j += 1;
                    continue;
                }
                if c == '`' {
                    break;
                }
                j += 1;
            }
            if j < chars.len() {
                subs.push(chars[start..j].iter().collect());
                i = j + 1;
            } else {
                subs.push(chars[start..].iter().collect());
                break;
            }
            continue;
        }
        i += 1;
    }

    subs
}

fn program_basename(token: &str) -> &str {
    let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
    base.strip_suffix(".exe").unwrap_or(base)
}

fn parse_env_assignment(tok: &str) -> Option<(&str, &str)> {
    let (k, v) = tok.split_once('=')?;
    if k.is_empty()
        || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || k.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some((k, v))
}

/// Splits a shell command line into simple command segments on unquoted `;`,
/// `&&`, `||`, `|`, and newlines.
fn split_shell_segments(cmd: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut chars = cmd.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' && !in_single {
            escaped = true;
            cur.push(c);
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            cur.push(c);
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            cur.push(c);
            continue;
        }
        if !in_single && !in_double {
            match c {
                ';' | '\n' => {
                    if !cur.trim().is_empty() {
                        segments.push(std::mem::take(&mut cur));
                    }
                    continue;
                }
                '&' if chars.peek() == Some(&'&') => {
                    chars.next();
                    if !cur.trim().is_empty() {
                        segments.push(std::mem::take(&mut cur));
                    }
                    continue;
                }
                '|' => {
                    if chars.peek() == Some(&'|') {
                        chars.next();
                    }
                    if !cur.trim().is_empty() {
                        segments.push(std::mem::take(&mut cur));
                    }
                    continue;
                }
                _ => {}
            }
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        segments.push(cur);
    }
    segments
}

fn tokenize_segment(seg: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for c in seg.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' && !in_single {
            escaped = true;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if !in_single && !in_double && c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash_input(cmd: &str) -> HookInput {
        HookInput {
            hook_event_name: PRE_TOOL_USE.to_string(),
            cwd: "/tmp".to_string(),
            tool_name: "Bash".to_string(),
            command: cmd.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn blocks_raw_gh_pr_merge_and_close() {
        for cmd in [
            "gh pr merge 42 --squash",
            "gh pr close 42 --comment duplicate",
            "git fetch origin && gh pr merge 99 --merge",
            "/usr/local/bin/gh -R owner/repo pr merge 7 --rebase",
            "env FOO=bar gh pr close 15",
            "echo $(gh pr merge 42 --squash)",
            "echo `gh pr close 42`",
            "echo \"$(gh pr merge 42)\"",
            "echo $(true && gh pr close 42)",
        ] {
            let out = run(&bash_input(cmd));
            assert!(refuses(&out), "expected refusal for: {cmd}");
        }
    }

    #[test]
    fn blocks_raw_gh_api_pr_mutations() {
        for cmd in [
            "gh api -X PUT repos/acme/waylode/pulls/42/merge",
            "gh api --method=PUT /repos/{owner}/{repo}/pulls/42/merge -f merge_method=squash",
            "gh api https://api.github.com/repos/acme/waylode/pulls/42/merge?commit_title=x",
            "gh api https://ghe.example.com/api/v3/repos/acme/waylode/pulls/99/merge",
            "gh -R acme/waylode api repos/acme/waylode/pulls/42/merge",
            "gh api repos/acme/waylode/pulls/42/merge",
            "gh api -X PATCH repos/acme/waylode/pulls/42 -f state=closed",
            "gh api --method PATCH /repos/{owner}/{repo}/pulls/42 -F state=closed",
            "gh api -X POST repos/acme/waylode/pulls/42 --raw-field=state=closed",
            "gh api -X PUT repos/acme/waylode/pulls/42 -fstate=closed",
            "gh api -X DELETE repos/acme/waylode/pulls/42 -f state=closed",
            "gh api repos/acme/waylode/pulls/42 -f state=closed",
            "gh api -X PATCH https://api.github.com/repos/acme/waylode/pulls/42?foo=bar --input close.json",
            "gh api repos/acme/waylode/pulls/42 --input=-",
            "gh api -X PATCH repos/acme/waylode/pulls/42 -F state=@state.txt",
            r#"gh api graphql -f query='mutation { mergePullRequest(input: {pullRequestId: "PR_1"}) { clientMutationId } }'"#,
            r#"gh api /graphql -F query='mutation { closePullRequest(input: {pullRequestId: "PR_1"}) { clientMutationId } }'"#,
            r#"gh api https://api.github.com/graphql --raw-field query='mutation { enablePullRequestAutoMerge(input: {pullRequestId: "PR_1"}) { clientMutationId } }'"#,
            "gh api graphql --input payload.json",
            "gh api graphql --input=-",
            "gh api graphql -F query=@mutation.graphql",
            "gh api graphql --field=query=@-",
            "echo $(gh api -X PUT repos/acme/waylode/pulls/42/merge)",
            "echo `gh api -X PATCH repos/acme/waylode/pulls/42 -f state=closed`",
            r#"echo "$(gh api graphql --input payload.json)""#,
        ] {
            let out = run(&bash_input(cmd));
            assert!(refuses(&out), "expected refusal for: {cmd}");
        }
    }

    #[test]
    fn blocks_admin_force_and_forged_approval_env_vars() {
        for cmd in [
            "gh pr merge 42 --squash --admin",
            "gh pr merge 42 --squash --force",
            "WAYLODE_PR_APPROVAL_RECEIPT=ok-1234 WAYLODE_PR_PLAN_HASH=abc123 gh pr merge 42 --squash --admin",
            "WAYLODE_PR_APPROVAL_RECEIPT=forged-receipt WAYLODE_PR_PLAN_HASH=abc123 gh pr merge 42 --squash",
            "export WAYLODE_PR_APPROVAL_RECEIPT=forged WAYLODE_PR_PLAN_HASH=abc; gh pr close 42",
        ] {
            let out = run(&bash_input(cmd));
            assert!(refuses(&out), "expected refusal for: {cmd}");
        }
    }

    #[test]
    fn allows_read_only_gh_and_non_pr_commands() {
        for cmd in [
            "gh pr list --state open",
            "gh pr view 42 --json headRefOid",
            "gh pr checks 42",
            "gh api repos/acme/waylode/pulls/42",
            "gh api -X GET repos/acme/waylode/pulls/42",
            r#"gh api graphql -f query='query { viewer { login } }'"#,
            "git status",
        ] {
            let out = run(&bash_input(cmd));
            assert!(!refuses(&out), "unexpected refusal for: {cmd}");
        }
    }
}
