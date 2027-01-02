// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The stash list and the backups of it. Ports of `stash.ts` and
//! `stashBackup.ts` in `src/lib/repos`.

use std::collections::HashSet;

use waylode_gpui_views::kit::format::date;

use crate::wire::{
    StashAction, StashBackup, StashEntry, StashList, StashesBroughtBack, StashesCleared,
};

pub const BACKUP_REFS: &str = "refs/gitpulse/stash-backup/";
pub const STALE: &str = "The stash list changed — refreshed. Try again.";
pub const BACKUPS_STAY: &str = "A backup stays until you remove it, and with it any password that was in a stash. To remove one, run the line below it in this repository. Git deletes the contents later, when it cleans up, so change such a password.";
/// Past this many changed files, picking them one by one is no help.
pub const PICKER_MAX: usize = 500;

/// A position and what is there. The position alone moves when another program
/// stashes.
pub fn key(entry: &StashEntry) -> String {
    format!("{}:{}", entry.index, entry.oid)
}

/// Actions go by these entries, so a list that does not add up is an error.
pub fn check(list: StashList) -> Result<StashList, String> {
    let mut seen = HashSet::new();
    let sound = list.entries.iter().all(|entry| {
        entry.selector == format!("stash@{{{}}}", entry.index)
            && (4..=64).contains(&entry.oid.len())
            && entry.oid.bytes().all(|byte| byte.is_ascii_hexdigit())
            && seen.insert(entry.index)
    });
    if sound {
        Ok(list)
    } else {
        Err("Invalid stash entry".into())
    }
}

impl StashAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Apply => "Apply",
            Self::Pop => "Apply & remove",
            Self::Drop => "Delete",
            Self::Branch => "Create branch",
        }
    }

    pub fn consequence(self) -> &'static str {
        match self {
            Self::Apply => "Restores these changes into your working tree and keeps the stash entry.",
            Self::Pop => "Restores these changes into your working tree and removes the stash entry.",
            Self::Drop => "Deletes this stash entry without restoring anything. The changes it holds are not recoverable from Waylode.",
            Self::Branch => "Creates and checks out a branch at the commit this stash was made on, restores the changes there and removes the stash entry. Use it when the changes no longer apply here.",
        }
    }

    pub fn is_destructive(self) -> bool {
        matches!(self, Self::Pop | Self::Drop)
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Pop => "pop",
            Self::Drop => "drop",
            Self::Branch => "branch",
        }
    }
}

pub fn title(entry: &StashEntry) -> &str {
    [&entry.message, &entry.subject]
        .into_iter()
        .map(|text| text.trim())
        .find(|text| !text.is_empty())
        .unwrap_or(&entry.selector)
}

pub fn subtitle(entry: &StashEntry) -> String {
    let id: String = entry.oid.chars().take(7).collect();
    match &entry.branch {
        Some(branch) if !branch.is_empty() => format!("on {branch} · {id}"),
        _ => id,
    }
}

fn stashes(count: usize) -> String {
    if count == 1 {
        "1 stash".into()
    } else {
        format!("{count} stashes")
    }
}

pub fn clear_question(count: usize) -> String {
    let which = if count == 1 {
        "the only stash".to_string()
    } else {
        format!("all {count} stashes")
    };
    format!("This removes {which} from the list. The list belongs to the repository, so it also holds the stashes made in its other worktrees and by other programs.\n\nWaylode first saves all of them in this repository, under {BACKUP_REFS}, and you can bring them back here. A backup stays until you remove it, and with it any password that was in a stash. The line that removes it is shown beside it. \"git push --mirror\" sends the backups to the remote as well, with every file in them.")
}

pub fn cleared(done: &StashesCleared) -> String {
    format!(
        "{} cleared. The backup is {}",
        stashes(done.count),
        done.backup
    )
}

pub fn brought_back(done: &StashesBroughtBack) -> String {
    format!("{} put back on the list", stashes(done.count))
}

pub fn backup_title(backup: &StashBackup) -> String {
    let when = date(backup.taken_at);
    if backup.problem.is_some() {
        return format!("Backup of {when} can't be read");
    }
    let part = match backup.missing {
        0 => " Nothing in it is missing from the list.".into(),
        1 if backup.count > 1 => " 1 of them is not on the list.".into(),
        some if some < backup.count => format!(" {some} of them are not on the list."),
        _ => String::new(),
    };
    format!("{}, saved on {when}.{part}", stashes(backup.count))
}

pub fn removal_line(backup: &StashBackup) -> String {
    format!("git update-ref --no-deref -d {}", backup.reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> StashEntry {
        StashEntry {
            index: 0,
            selector: "stash@{0}".into(),
            oid: "aabbccddeeff0011".into(),
            subject: "On main: half-done parser".into(),
            message: "half-done parser".into(),
            branch: Some("main".into()),
            timestamp: 1_700_000_000,
        }
    }

    fn list(entries: Vec<StashEntry>) -> Result<StashList, String> {
        check(StashList {
            entries,
            truncated: true,
        })
    }

    #[test]
    fn the_same_stash_twice_has_two_places() {
        let second = StashEntry {
            index: 1,
            selector: "stash@{1}".into(),
            ..entry()
        };
        assert_ne!(key(&entry()), key(&second));
        let read = list(vec![entry(), second]).unwrap();
        assert!(read.truncated && read.entries.len() == 2);
    }

    #[test]
    fn a_list_that_does_not_add_up_is_an_error() {
        for bad in [
            StashEntry {
                selector: "stash@{9}".into(),
                ..entry()
            },
            StashEntry {
                oid: "--help".into(),
                ..entry()
            },
            StashEntry {
                oid: "ab".into(),
                ..entry()
            },
        ] {
            assert!(list(vec![bad]).is_err());
        }
        assert!(list(vec![entry(), entry()]).is_err());
    }

    #[test]
    fn an_action_says_whether_the_entry_survives() {
        let says = |action: StashAction, words: &str| assert!(action.consequence().contains(words));
        says(StashAction::Apply, "keeps the stash entry");
        says(StashAction::Pop, "removes the stash entry");
        says(StashAction::Drop, "not recoverable");
        says(StashAction::Branch, "checks out a branch");
        assert!(StashAction::Pop.is_destructive() && StashAction::Drop.is_destructive());
        assert!(!StashAction::Apply.is_destructive() && !StashAction::Branch.is_destructive());
    }

    #[test]
    fn a_title_falls_back_until_there_is_one() {
        assert_eq!(title(&entry()), "half-done parser");
        let no_message = StashEntry {
            message: "  ".into(),
            ..entry()
        };
        assert_eq!(title(&no_message), "On main: half-done parser");
        let none = StashEntry {
            subject: String::new(),
            ..no_message
        };
        assert_eq!(title(&none), "stash@{0}");
        assert_eq!(subtitle(&entry()), "on main · aabbccd");
        assert_eq!(
            subtitle(&StashEntry {
                branch: None,
                ..entry()
            }),
            "aabbccd"
        );
    }

    #[test]
    fn clearing_says_how_many_whose_and_where_they_go() {
        let question = clear_question(4);
        for part in [
            "all 4 stashes",
            "other worktrees",
            BACKUP_REFS,
            "stays until you remove it",
            "password",
            "git push --mirror",
        ] {
            assert!(question.contains(part), "{part}");
        }
        assert!(clear_question(1).contains("the only stash"));
        let done = StashesCleared {
            count: 1,
            backup: "refs/x".into(),
        };
        assert_eq!(cleared(&done), "1 stash cleared. The backup is refs/x");
        assert_eq!(
            brought_back(&StashesBroughtBack { count: 2 }),
            "2 stashes put back on the list"
        );
    }

    #[test]
    fn a_backup_says_when_and_what_is_missing() {
        let backup = |count, missing, problem: Option<&str>| StashBackup {
            reference: format!("{BACKUP_REFS}1-abc"),
            taken_at: 1_798_000_000,
            count,
            missing,
            problem: problem.map(Into::into),
        };
        let all = backup_title(&backup(3, 3, None));
        assert!(all.starts_with("3 stashes, saved on ") && all.ends_with('.'));
        assert!(!all.contains("not on the list"));
        assert!(backup_title(&backup(3, 1, None)).contains("1 of them is not on the list"));
        assert!(backup_title(&backup(3, 0, None)).contains("Nothing in it is missing"));
        assert!(backup_title(&backup(0, 0, Some("damaged"))).contains("can't be read"));
        assert_eq!(
            removal_line(&backup(3, 3, None)),
            format!("git update-ref --no-deref -d {BACKUP_REFS}1-abc")
        );
    }
}
