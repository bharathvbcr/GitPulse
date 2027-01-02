// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a commit is made of besides its files. Ports of `coAuthors.ts`,
//! `commitTemplate.ts`, `sessionAttribution.ts` and `gitPreflight.ts`, and of
//! the words of `harnessStore.ts` about a policy verdict.

use crate::wire::{CommitSessionContext, PolicyStatus, PolicyVerdict};

const FIELD_MAX: usize = 200;
const RECENT_MAX: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoAuthor {
    pub name: String,
    pub email: String,
}

impl CoAuthor {
    pub fn trailer(&self) -> String {
        format!("Co-authored-by: {} <{}>", self.name, self.email)
    }
}

/// Both fields end up in a commit message, so nothing in them may start a new
/// line or a new trailer.
pub fn co_author(name: &str, email: &str) -> Result<CoAuthor, String> {
    let control = |text: &str| text.chars().any(|c| c.is_ascii_control());
    let bracket = |text: &str| text.contains(['<', '>']);
    if control(name) || control(email) {
        return Err(
            "Co-author name and email cannot contain control characters or newlines.".into(),
        );
    }
    let (name, email) = (name.trim(), email.trim());
    let too_long = |what| {
        Err(format!(
            "Co-author {what} must be {FIELD_MAX} characters or fewer."
        ))
    };
    if name.is_empty() {
        return Err("Co-author name cannot be empty.".into());
    }
    if name.chars().count() > FIELD_MAX {
        return too_long("name");
    }
    if bracket(name) {
        return Err("Co-author name cannot contain '<', '>', or control characters.".into());
    }
    if email.is_empty() {
        return Err("Co-author email cannot be empty.".into());
    }
    if email.chars().count() > FIELD_MAX {
        return too_long("email");
    }
    if bracket(email) || email.contains(char::is_whitespace) {
        return Err(
            "Co-author email cannot contain whitespace, '<', '>', or control characters.".into(),
        );
    }
    match email.split('@').collect::<Vec<_>>()[..] {
        [local, domain] if !local.is_empty() && !domain.is_empty() => Ok(CoAuthor {
            name: name.to_string(),
            email: email.to_string(),
        }),
        _ => Err("Co-author email must be a valid local@domain address.".into()),
    }
}

/// Reads `Name <email>`.
pub fn parse_co_author(text: &str) -> Result<CoAuthor, String> {
    if text.chars().any(|c| c.is_ascii_control()) {
        return Err("Co-author input cannot contain control characters or newlines.".into());
    }
    let text = text.trim();
    if text.is_empty() {
        return Err("Enter a co-author as Name <email>.".into());
    }
    match text.strip_suffix('>').and_then(|rest| rest.split_once('<')) {
        Some((name, email)) if !name.is_empty() && !email.is_empty() => co_author(name, email),
        _ => Err("Use the format Name <email@domain>.".into()),
    }
}

/// The people of the last commits, each once.
pub fn recent_co_authors<'a>(
    commits: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<CoAuthor> {
    let mut found: Vec<CoAuthor> = Vec::new();
    for author in commits
        .into_iter()
        .filter_map(|(name, email)| co_author(name, email).ok())
    {
        if found.len() == RECENT_MAX {
            break;
        }
        let email = author.email.to_lowercase();
        if !found
            .iter()
            .any(|known| known.email.to_lowercase() == email)
        {
            found.push(author);
        }
    }
    found
}

pub fn has_trailer(message: &str, trailer: &str) -> bool {
    let wanted = trailer.trim().to_lowercase();
    !wanted.is_empty()
        && message
            .lines()
            .any(|line| line.trim().to_lowercase() == wanted)
}

fn is_trailer(line: &str) -> bool {
    line.trim().split_once(':').is_some_and(|(key, value)| {
        key.starts_with(|c: char| c.is_ascii_alphabetic())
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && value.starts_with(char::is_whitespace)
            && !value.trim().is_empty()
    })
}

/// Whether the last paragraph is trailers, under a subject.
fn ends_with_trailers(message: &str) -> bool {
    let lines: Vec<&str> = message.lines().collect();
    let block = lines
        .iter()
        .rev()
        .take_while(|line| !line.trim().is_empty())
        .count();
    block > 0
        && lines.len() >= block + 2
        && lines[lines.len() - block..]
            .iter()
            .all(|line| is_trailer(line))
}

pub fn append_trailer(message: &str, trailer: &str) -> String {
    let trailer = trailer.trim();
    if trailer.is_empty() || has_trailer(message, trailer) {
        return message.to_string();
    }
    let message = message.trim_end();
    if message.is_empty() {
        trailer.to_string()
    } else if ends_with_trailers(message) || is_only_co_authors(message) {
        format!("{message}\n{trailer}")
    } else {
        format!("{message}\n\n{trailer}")
    }
}

/// Amending with such a message would replace the subject with a trailer.
pub fn is_only_co_authors(message: &str) -> bool {
    let mut lines = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .peekable();
    lines.peek().is_some() && lines.all(|line| line.to_lowercase().starts_with("co-authored-by:"))
}

/// Whether the draft is still the repository's commit template.
pub fn is_unedited_template(template: Option<&str>, draft: &str) -> bool {
    template.is_some_and(|template| !draft.trim().is_empty() && draft.trim() == template.trim())
}

/// What the message box should hold once the template is known, or `None` to
/// leave it. A new message starts from the template; an amend does not.
pub fn template_draft(template: Option<&str>, draft: &str, new_message: bool) -> Option<String> {
    let template = template?;
    if new_message {
        draft.trim().is_empty().then(|| template.to_string())
    } else {
        is_unedited_template(Some(template), draft).then(String::new)
    }
}

/// An agent that runs in a terminal. The host lists them: a view cannot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    /// The program it was started with, such as `claude`.
    pub launcher: String,
    pub label: String,
    pub title: String,
    /// The checkout it works in, and the repository it was opened for.
    pub checkout: String,
    pub repo: String,
    pub is_active: bool,
}

impl Session {
    pub fn display(&self) -> String {
        let first = |texts: &[&str]| {
            texts
                .iter()
                .map(|text| text.trim())
                .find(|text| !text.is_empty())
                .map(str::to_string)
        };
        let label = first(&[&self.label, &self.launcher]).unwrap_or_else(|| "Session".into());
        match self.title.trim() {
            "" => label,
            title => format!("{label} · {title}"),
        }
    }

    fn context(&self) -> CommitSessionContext {
        let words = |text: &str| {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        CommitSessionContext {
            session_id: self.id.trim().to_string(),
            actor_kind: words(&self.launcher).unwrap_or_else(|| "agent".into()),
            transcript_path: None,
            summary: words(&self.title).or_else(|| words(&self.label)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Attribution {
    #[default]
    Auto,
    Unattributed,
    Session(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    pub candidates: Vec<Session>,
    pub chosen: Option<usize>,
    /// Several could have made the commit, and none was chosen.
    pub ambiguous: bool,
}

impl Resolved {
    pub fn session(&self) -> Option<&Session> {
        self.candidates.get(self.chosen?)
    }

    pub fn context(&self) -> Option<CommitSessionContext> {
        self.session().map(Session::context)
    }
}

/// Which session a commit is recorded for. One that is not sure is none.
pub fn resolve_session(choice: &Attribution, sessions: &[Session], repo: &str) -> Resolved {
    let same = |path: &str| path.trim_end_matches('/') == repo.trim_end_matches('/');
    let mut candidates: Vec<Session> = Vec::new();
    for session in sessions {
        let id = session.id.trim();
        let here = same(&session.checkout) || same(&session.repo);
        if !id.is_empty() && here && !candidates.iter().any(|known| known.id.trim() == id) {
            candidates.push(session.clone());
        }
    }
    let explicit = match choice {
        Attribution::Session(wanted) => candidates
            .iter()
            .position(|session| session.id.trim() == wanted.trim()),
        _ => None,
    };
    let active: Vec<usize> = (0..candidates.len())
        .filter(|at| candidates[*at].is_active)
        .collect();
    let (chosen, ambiguous) = match (choice, explicit) {
        (Attribution::Unattributed, _) => (None, false),
        (_, Some(at)) => (Some(at), false),
        _ => match (candidates.len(), &active[..]) {
            (0, _) => (None, false),
            (1, _) => (Some(0), false),
            (_, [only]) => (Some(*only), false),
            _ => (None, true),
        },
    };
    Resolved {
        candidates,
        chosen,
        ambiguous,
    }
}

/// Why a name and an email cannot be the author of commits.
pub fn identity_problem(name: &str, email: &str) -> Option<&'static str> {
    let (name, email) = (name.trim(), email.trim());
    let control = |text: &str| text.chars().any(|c| c.is_ascii_control());
    if name.is_empty() || name.chars().count() > 256 || control(name) {
        return Some("Enter a name of 1 to 256 printable characters.");
    }
    if name.contains(['<', '>']) {
        return Some("A name cannot contain < or >.");
    }
    let odd = control(email) || email.contains(|c: char| c.is_whitespace() || "<>".contains(c));
    let address = email
        .rsplit_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty());
    if email.chars().count() > 320 || odd || !address {
        return Some("Enter an email address such as you@example.org.");
    }
    None
}

pub fn verdict_label(verdict: &PolicyVerdict) -> &'static str {
    match verdict.status {
        PolicyStatus::Allowed => "Policy: clean",
        PolicyStatus::Demoted => "Policy: allowed (no task scope)",
        PolicyStatus::Granted => "Policy: allowed by grant",
        PolicyStatus::Widened => "Policy: allowed by widened scope",
        PolicyStatus::Degraded => "Policy: allowed, not fully checked",
        PolicyStatus::Warned => "Policy: allowed with a warning",
        PolicyStatus::Blocked => "Policy: blocked",
        PolicyStatus::Unchecked => "Policy: not checked",
    }
}

pub fn verdict_detail(verdict: &PolicyVerdict) -> String {
    match verdict.status {
        PolicyStatus::Allowed => "The Manvi gate ran and no rule fired.".to_string(),
        PolicyStatus::Demoted if !verdict.demoted.is_empty() => verdict.demoted.clone(),
        PolicyStatus::Demoted | PolicyStatus::Warned => verdict.reason.clone(),
        PolicyStatus::Granted if verdict.granted_by.is_empty() => {
            format!("{} waived by grant {}.", verdict.rule, verdict.grant_id)
        }
        PolicyStatus::Granted => format!(
            "{} waived by {} ({}).",
            verdict.rule, verdict.granted_by, verdict.grant_id
        ),
        PolicyStatus::Widened => format!(
            "Authorized by scope the agent added to its own task: {}.",
            verdict.widened
        ),
        PolicyStatus::Degraded => format!(
            "Allowed, but these checks couldn't run: {}.",
            verdict.degraded.join(", ")
        ),
        PolicyStatus::Blocked => format!("{}: {}", verdict.rule, verdict.reason),
        PolicyStatus::Unchecked => format!("No gate ran: {}", verdict.detail),
    }
}

pub const QUICK_CONFLICTS: &str = "Resolve merge conflicts before committing.";
pub const QUICK_EMPTY: &str = "Nothing to commit.";

#[cfg(test)]
mod tests {
    use super::*;

    const ADA: &str = "Co-authored-by: Ada Lovelace <ada@example.com>";
    const GRACE: &str = "Co-authored-by: Grace Hopper <grace@navy.mil>";

    #[test]
    fn recent_authors_are_listed_once_and_only_when_valid() {
        let found = recent_co_authors([
            ("Ada Lovelace", "ada@example.com"),
            ("Ada L.", "ADA@EXAMPLE.COM"),
            ("Bad\nActor", "bad@example.com"),
            ("No Email", "not-an-email"),
            ("Grace Hopper", "grace@navy.mil"),
        ]);
        let trailers: Vec<_> = found.iter().map(CoAuthor::trailer).collect();
        assert_eq!(trailers, [ADA, GRACE]);
    }

    #[test]
    fn a_co_author_cannot_smuggle_in_another_trailer() {
        let long = "a".repeat(FIELD_MAX + 1);
        for (name, email) in [
            ("Alice\nSigned-off-by: Evil", "alice@example.com"),
            ("Alice\rBob", "alice@example.com"),
            ("Alice\0", "alice@example.com"),
            ("Alice <admin>", "alice@example.com"),
            ("Alice", "alice @example.com"),
            ("Alice", "alice@exam>ple.com"),
            ("Alice", "alice"),
            ("Alice", "@example.com"),
            ("Alice", "alice@"),
            ("Alice", "a@b@c"),
            (&long, "a@b.com"),
            ("Alice", &format!("{long}@b.com")),
        ] {
            assert!(co_author(name, email).is_err(), "{name:?} {email:?}");
        }
        assert_eq!(
            parse_co_author("  Linus Torvalds <torvalds@linux-foundation.org>  ")
                .unwrap()
                .trailer(),
            "Co-authored-by: Linus Torvalds <torvalds@linux-foundation.org>"
        );
        for text in [
            "",
            "Alice\n<a@b.c>",
            "Alice <a@b.c> extra",
            "<a@b.c>",
            "Alice <>",
        ] {
            assert!(parse_co_author(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn trailers_follow_one_empty_line_and_are_not_repeated() {
        let once = append_trailer("feat: add engine", ADA);
        assert_eq!(once, format!("feat: add engine\n\n{ADA}"));
        assert_eq!(append_trailer(&once, &ADA.to_uppercase()), once);
        assert_eq!(
            append_trailer(&once, GRACE),
            format!("feat: add engine\n\n{ADA}\n{GRACE}")
        );
        assert_eq!(append_trailer("  \n", ADA), ADA);
        // A subject that looks like a trailer is still a subject.
        assert_eq!(append_trailer("fix: it", ADA), format!("fix: it\n\n{ADA}"));
    }

    #[test]
    fn a_message_of_only_trailers_is_recognised() {
        assert!(!is_only_co_authors(""));
        assert!(!is_only_co_authors("  \n "));
        assert!(is_only_co_authors(&format!("{ADA}\n{GRACE}")));
        assert!(!is_only_co_authors(&format!("fix: keep\n\n{ADA}")));
    }

    #[test]
    fn a_template_starts_a_message_and_leaves_an_amend() {
        let template = Some("# Why\n");
        assert_eq!(
            template_draft(template, " ", true).as_deref(),
            Some("# Why\n")
        );
        assert_eq!(template_draft(template, "mine", true), None);
        assert_eq!(
            template_draft(template, "# Why", false).as_deref(),
            Some("")
        );
        assert_eq!(template_draft(template, "mine", false), None);
        assert_eq!(template_draft(None, "", true), None);
        assert!(is_unedited_template(template, " # Why"));
        assert!(!is_unedited_template(Some(""), ""));
    }

    fn session(id: &str, checkout: &str, active: bool) -> Session {
        Session {
            id: id.into(),
            launcher: "claude".into(),
            label: "Claude".into(),
            title: format!("Work {id}"),
            checkout: checkout.into(),
            repo: checkout.into(),
            is_active: active,
        }
    }

    #[test]
    fn one_session_is_taken_and_several_are_ambiguous() {
        let auto = Attribution::Auto;
        let one = [session("a", "/r", false), session("b", "/other", true)];
        let found = resolve_session(&auto, &one, "/r/");
        assert_eq!(found.context().unwrap().session_id, "a");
        assert_eq!(found.context().unwrap().summary.as_deref(), Some("Work a"));
        assert_eq!(found.session().unwrap().display(), "Claude · Work a");

        let two = [session("a", "/r", false), session("b", "/r", false)];
        let found = resolve_session(&auto, &two, "/r");
        assert!(found.ambiguous && found.context().is_none());
        let focused = [session("a", "/r", false), session("b", "/r", true)];
        assert_eq!(resolve_session(&auto, &focused, "/r").chosen, Some(1));
        let both = [session("a", "/r", true), session("b", "/r", true)];
        assert!(resolve_session(&auto, &both, "/r").ambiguous);
    }

    #[test]
    fn a_choice_wins_and_one_that_is_gone_falls_back() {
        let two = [session("a", "/r", false), session("b", "/r", false)];
        let pick = |id: &str| resolve_session(&Attribution::Session(id.into()), &two, "/r");
        assert_eq!(pick("b").chosen, Some(1));
        assert!(pick("gone").ambiguous);
        let none = resolve_session(&Attribution::Unattributed, &two, "/r");
        assert!(none.chosen.is_none() && !none.ambiguous);
        let nameless = [session(" ", "/r", true)];
        assert!(resolve_session(&Attribution::Auto, &nameless, "/r")
            .candidates
            .is_empty());
    }

    #[test]
    fn an_identity_needs_a_name_and_an_address() {
        assert_eq!(identity_problem("Ada", "ada@example.org"), None);
        for (name, email) in [
            ("", "a@b"),
            ("A\u{7}", "a@b"),
            ("A <x>", "a@b"),
            ("Ada", ""),
            ("Ada", "a b@c"),
            ("Ada", "@b"),
            ("Ada", "a@"),
        ] {
            assert!(
                identity_problem(name, email).is_some(),
                "{name:?} {email:?}"
            );
        }
    }

    #[test]
    fn a_verdict_that_did_not_run_is_not_a_pass() {
        let verdict = PolicyVerdict {
            status: PolicyStatus::Unchecked,
            detail: "no engine".into(),
            ..Default::default()
        };
        assert_eq!(verdict_label(&verdict), "Policy: not checked");
        assert_eq!(verdict_detail(&verdict), "No gate ran: no engine");
        let granted = PolicyVerdict {
            status: PolicyStatus::Granted,
            rule: "R1".into(),
            grant_id: "g".into(),
            ..Default::default()
        };
        assert_eq!(verdict_detail(&granted), "R1 waived by grant g.");
    }
}
