// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Terminal hosts that earlier versions left running, as this app finds them.
//!
//! Every connection to this app's own host asks them once, on a thread of its
//! own: a host that is slow to answer holds up no terminal. One with no sessions
//! is asked to exit; one with sessions is recorded for `legacy_hosts()`.
//!
//! What could not be asked is recorded as that, never as nothing: a host that
//! took the connection and gave no usable answer, or a folder that could not be
//! looked in. Its sessions may still run, so the session ledger leaves them
//! unverified, and it is asked again ([`RETRY_DELAYS`]) until it answers or is
//! gone. Only a socket nothing listens at is passed over in silence.

use super::super::legacy::{self, LegacyHostReport, LegacyStatus};
use super::{lock, probe, skew, Inner, ProbeError, PROBE_DEADLINE};
use crate::terminal::host::proto::{Hello, Request, Retired, PROTOCOL};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

/// The longest a connect, or the ledger, waits for the first answers.
pub(super) const WAIT: Duration = Duration::from_secs(10);
/// The waits before each further try at what could not be asked, some nine
/// minutes in all. Opening Sessions asks again after that.
const RETRY_DELAYS: [Duration; 9] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(300),
];
/// Host sockets looked at in one folder.
const MAX_HOSTS: usize = 64;

/// How long one host may take over its introduction, and over each part of its
/// listing.
#[derive(Clone, Copy)]
struct Patience {
    hello: Duration,
    list: Duration,
}

const FIRST: Patience = Patience {
    hello: PROBE_DEADLINE,
    list: Duration::from_secs(10),
};
const AGAIN: Patience = Patience {
    hello: Duration::from_secs(10),
    list: Duration::from_secs(10),
};
/// What a person waiting at the Sessions list allows all hosts together.
const ASKED_BY_A_PERSON: Duration = Duration::from_secs(4);

/// What the last look found.
#[derive(Clone, Default, PartialEq)]
struct Found {
    hosts: Vec<LegacyHostReport>,
    /// A folder could not be looked in, so there may be hosts not in `hosts`.
    unknown: bool,
    /// What the person is told, each with the socket or folder it is about.
    notes: Vec<(PathBuf, String)>,
}

impl Found {
    fn unsettled(&self) -> bool {
        self.unknown || self.hosts.iter().any(|host| unasked(&host.status))
    }

    fn cannot_look(&mut self, dir: &Path, why: &str) {
        self.unknown = true;
        self.notes.push((
            dir.to_path_buf(),
            format!(
                "Waylode could not look for an earlier version's terminal host in {}: {why}. Sessions may still be running there, so Waylode asks before it reopens one.",
                dir.display()
            ),
        ));
    }
}

/// The host is there and did not say what it holds.
fn unasked(status: &LegacyStatus) -> bool {
    matches!(
        status,
        LegacyStatus::Refused { .. } | LegacyStatus::Failed { .. }
    )
}

/// Counts connections to this app's own host and the looks made for them.
#[derive(Default)]
struct Turn {
    /// Connections opened. Raised before one can be used, so no caller finds a
    /// connection whose earlier hosts look as if they had been asked.
    opened: u64,
    /// The newest of them whose earlier hosts were asked.
    asked: u64,
    /// Looks finished.
    looks: u64,
}

/// Told which connection looks, counted from 1, and whether it is its first look.
#[cfg(test)]
type Seam = Arc<dyn Fn(u64, bool) + Send + Sync>;

/// The record of earlier hosts, and who is asking them.
#[derive(Default)]
pub(super) struct Earlier {
    found: Mutex<Found>,
    turn: Mutex<Turn>,
    turned: Condvar,
    /// Held for one look, so two do not overwrite each other.
    looking: Mutex<()>,
    /// Run before each look a connection makes, so a test can hold it there.
    #[cfg(test)]
    seam: Mutex<Option<Seam>>,
    /// Folders of earlier versions a test adds to those of this app.
    #[cfg(test)]
    also: Mutex<Vec<PathBuf>>,
}

impl Earlier {
    /// A connection is about to be usable; its earlier hosts are not asked yet.
    pub(super) fn connection_opened(&self) {
        lock(&self.turn).opened += 1;
    }

    /// Waits until the earlier hosts were asked for the newest connection.
    /// False when `within` passed first, or when there was no connection.
    pub(super) fn wait(&self, within: Duration) -> bool {
        self.wait_until(within, |turn| turn.opened > 0 && turn.asked >= turn.opened)
    }

    fn wait_until(&self, within: Duration, done: impl Fn(&Turn) -> bool) -> bool {
        let deadline = Instant::now() + within;
        let mut turn = lock(&self.turn);
        while !done(&turn) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            turn = self
                .turned
                .wait_timeout(turn, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    pub(super) fn hosts(&self) -> Vec<LegacyHostReport> {
        lock(&self.found).hosts.clone()
    }

    /// The recorded hosts, and whether there may be others.
    pub(super) fn hosts_and_unknown(&self) -> (Vec<LegacyHostReport>, bool) {
        let found = lock(&self.found);
        (found.hosts.clone(), found.unknown)
    }

    pub(super) fn notes(&self) -> Vec<String> {
        let found = lock(&self.found);
        found.notes.iter().map(|(_, note)| note.clone()).collect()
    }

    #[cfg(test)]
    pub(super) fn before_each_look(&self, seam: impl Fn(u64, bool) + Send + Sync + 'static) {
        *lock(&self.seam) = Some(Arc::new(seam));
    }

    #[cfg(test)]
    fn seam(&self, opened: u64, first: bool) {
        let seam = lock(&self.seam).clone();
        if let Some(seam) = seam {
            seam(opened, first);
        }
    }

    #[cfg(test)]
    pub(super) fn look_also_in(&self, dir: PathBuf) {
        lock(&self.also).push(dir);
    }

    #[cfg(test)]
    pub(super) fn wait_for_looks(&self, looks: u64, within: Duration) -> bool {
        self.wait_until(within, |turn| turn.looks >= looks)
    }

    /// Waits until everything found has been asked or is gone.
    #[cfg(test)]
    pub(super) fn wait_until_settled(&self, within: Duration) -> bool {
        self.wait_until(within, |_| !lock(&self.found).unsettled())
    }
}

/// What one look came to.
#[derive(Clone, Copy)]
struct Looked {
    /// Something could not be asked.
    unsettled: bool,
    /// It found something else than the look before.
    changed: bool,
}

/// Ends a connection's first look, whatever became of it: one that did not
/// finish found out nothing.
struct FirstLook<'a> {
    earlier: &'a Earlier,
    opened: u64,
    finished: bool,
}

impl Drop for FirstLook<'_> {
    fn drop(&mut self) {
        if !self.finished {
            lock(&self.earlier.found).unknown = true;
        }
        let mut turn = lock(&self.earlier.turn);
        turn.asked = turn.asked.max(self.opened);
        drop(turn);
        self.earlier.turned.notify_all();
    }
}

impl Inner {
    /// Asks the hosts of earlier versions for the connection just opened, without
    /// making its opener wait, and then again those that could not be asked.
    pub(super) fn ask_earlier_hosts(self: &Arc<Self>) {
        let opened = lock(&self.earlier.turn).opened;
        let inner = Arc::clone(self);
        let spawned = crate::supervisor::spawn_one_of_many(
            "terminal-earlier-hosts",
            "earlier terminal hosts",
            move || {
                let unsettled = inner.first_look(opened);
                // Weak from here: the retries last minutes, and must not keep
                // the connection of a client that is gone.
                let weak = Arc::downgrade(&inner);
                drop(inner);
                if unsettled {
                    look_again(&weak, opened);
                }
            },
        );
        if let Err(error) = spawned {
            log::warn!(target: "terminal", "earlier terminal hosts are asked once only: {error}");
            self.first_look(opened);
        }
    }

    fn first_look(&self, opened: u64) -> bool {
        let mut look = FirstLook {
            earlier: &self.earlier,
            opened,
            finished: false,
        };
        #[cfg(test)]
        self.earlier.seam(opened, true);
        let looked = self.look(PROTOCOL, FIRST);
        look.finished = true;
        if let Some(events) = self.events() {
            events.host_adopted();
        }
        // Told after: whoever acts on it asks whether this look has ended.
        drop(look);
        self.tell(looked);
        looked.unsettled
    }

    fn tell(&self, looked: Looked) {
        if looked.changed {
            if let Some(events) = self.events() {
                events.earlier_hosts_changed();
            }
        }
    }

    /// One look at every earlier host.
    fn look(&self, current: u32, patience: Patience) -> Looked {
        let looking = lock(&self.earlier.looking);
        self.look_holding(&looking, current, patience)
    }

    fn look_holding(
        &self,
        _looking: &std::sync::MutexGuard<'_, ()>,
        current: u32,
        patience: Patience,
    ) -> Looked {
        let earlier = if super::super::default_dir().as_ref() == Some(&self.config.dir) {
            super::super::earlier_dirs()
        } else {
            Default::default()
        };
        let mut found = Found::default();
        for (dir, why) in &earlier.unusable {
            found.cannot_look(dir, why);
        }
        let dirs = earlier.dirs.iter().map(PathBuf::as_path);
        #[cfg(test)]
        let also = lock(&self.earlier.also).clone();
        #[cfg(test)]
        let dirs = dirs.chain(also.iter().map(PathBuf::as_path));
        self.look_into(found, current, dirs, patience)
    }

    /// [`Self::look`] in this app's own folder, for an app that speaks
    /// `current`: the protocol is a parameter so a test can be the app of a later
    /// protocol without this build bumping its own.
    #[cfg(test)]
    pub(super) fn probe_other_protocols_for(&self, current: u32) {
        self.look(current, FIRST);
    }

    #[cfg(test)]
    pub(super) fn probe_other_protocols_in<'a>(
        &self,
        current: u32,
        earlier: impl IntoIterator<Item = &'a Path>,
    ) {
        self.look_into(Found::default(), current, earlier, FIRST);
    }

    fn look_into<'a>(
        &self,
        mut found: Found,
        current: u32,
        earlier: impl IntoIterator<Item = &'a Path>,
        patience: Patience,
    ) -> Looked {
        // In this app's own folder a host of its protocol is its own. In the
        // others it is an earlier version's, whatever it speaks, and is greeted
        // in its own protocol.
        let own = self.config.dir.as_path();
        look_in(own, Some(current), current, patience, &mut found);
        for dir in earlier.into_iter().filter(|dir| *dir != own) {
            look_in(dir, None, current, patience, &mut found);
        }
        self.record(found)
    }

    fn record(&self, found: Found) -> Looked {
        let unsettled = found.unsettled();
        let before = std::mem::replace(&mut *lock(&self.earlier.found), found.clone());
        for (about, note) in &found.notes {
            if !before.notes.iter().any(|(_, known)| known == note) {
                log::warn!(target: "terminal", "{note} ({})", about.display());
            }
        }
        lock(&self.earlier.turn).looks += 1;
        self.earlier.turned.notify_all();
        Looked {
            unsettled,
            changed: before.hosts != found.hosts || before.unknown != found.unknown,
        }
    }

    /// Asks the recorded hosts again now, for a person who is waiting. One that
    /// exited since leaves the record.
    pub(super) fn rescan(&self) -> Vec<LegacyHostReport> {
        let looks = lock(&self.earlier.turn).looks;
        let looking = lock(&self.earlier.looking);
        let before = lock(&self.earlier.found).clone();
        if before.unsettled() {
            // A look that finished while this waited for its turn is the answer.
            if lock(&self.earlier.turn).looks == looks {
                let unasked = before.hosts.iter().filter(|h| unasked(&h.status)).count();
                let each = ASKED_BY_A_PERSON / u32::try_from(unasked.max(1)).unwrap_or(u32::MAX);
                let patience = Patience {
                    hello: each,
                    list: each,
                };
                self.tell(self.look_holding(&looking, PROTOCOL, patience));
            }
            return self.earlier.hosts();
        }
        let mut found = before.clone();
        found.hosts = before
            .hosts
            .into_iter()
            .filter_map(|report| {
                let dir = report.socket.parent().unwrap_or(&self.config.dir);
                let now = legacy::inspect(dir, report.protocol);
                let status = report.status.after_rescan(now)?;
                Some(LegacyHostReport { status, ..report })
            })
            .collect();
        let hosts = found.hosts.clone();
        found
            .notes
            .retain(|(about, _)| hosts.iter().any(|host| host.socket == *about));
        self.tell(self.record(found));
        hosts
    }
}

/// Asks again what could not be asked, ever further apart, until it answers, is
/// gone, the app leaves or opens another connection, or the tries are spent.
fn look_again(weak: &Weak<Inner>, opened: u64) {
    for delay in RETRY_DELAYS {
        let until = Instant::now() + delay;
        let inner = loop {
            let Some(inner) = weak.upgrade() else { return };
            if inner.leaving.load(Ordering::Acquire) || lock(&inner.earlier.turn).opened != opened {
                return;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break inner;
            }
            drop(inner);
            std::thread::sleep(left.min(Duration::from_millis(100)));
        };
        // They may have been asked meanwhile, for the person.
        if !lock(&inner.earlier.found).unsettled() {
            return;
        }
        #[cfg(test)]
        inner.earlier.seam(opened, false);
        let looked = inner.look(PROTOCOL, AGAIN);
        inner.tell(looked);
        if !looked.unsettled {
            return;
        }
    }
    log::warn!(target: "terminal", "an earlier terminal host still cannot be asked; opening Sessions asks it again");
}

/// Asks every host with a socket in `dir`, but not one of the protocol `own`.
fn look_in(dir: &Path, own: Option<u32>, current: u32, patience: Patience, found: &mut Found) {
    let sockets = match sockets_in(dir) {
        Ok(sockets) => sockets,
        Err(why) => return found.cannot_look(dir, &why),
    };
    for (protocol, socket) in sockets {
        if own == Some(protocol) {
            continue;
        }
        let greet = own.unwrap_or(protocol);
        if let Some((status, note)) = ask(dir, protocol, &socket, greet, current, patience) {
            found.notes.push((socket.clone(), note));
            found.hosts.push(LegacyHostReport {
                protocol,
                socket,
                status,
            });
        }
    }
}

/// The host sockets in `dir`; none when there is no such folder.
fn sockets_in(dir: &Path) -> Result<Vec<(u32, PathBuf)>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut sockets = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        if let Some(protocol) = name.to_str().and_then(super::super::socket_protocol) {
            sockets.push((protocol, entry.path()));
        }
    }
    if sockets.len() > MAX_HOSTS {
        return Err(format!("it holds more than {MAX_HOSTS} host sockets"));
    }
    sockets.sort();
    Ok(sockets)
}

/// Introduces this app to one host. `None` when nothing is there, or when it had
/// no sessions; else its state and what the person is told.
fn ask(
    dir: &Path,
    protocol: u32,
    socket: &Path,
    greet: u32,
    current: u32,
    patience: Patience,
) -> Option<(LegacyStatus, String)> {
    let request = Request::Hello {
        protocol: greet,
        build: crate::updates::CURRENT_VERSION.to_owned(),
    };
    let hello = probe(socket, request, patience.hello).and_then(|value| {
        serde_json::from_value::<Hello>(value).map_err(|e| ProbeError::Failed(e.to_string()))
    });
    let cannot_ask = |status: LegacyStatus, why: &str| {
        let note = format!(
            "A terminal host from an earlier Waylode version (protocol {protocol}) could not be asked what it runs: {why}. Its sessions may still be running, so until it answers or exits, Waylode asks before it reopens an earlier session. Waylode asks the host again."
        );
        Some((status, note))
    };
    let hello = match hello {
        Ok(hello) => hello,
        // Nothing listening: a socket a dead host left. Not ours to delete; its
        // own next start replaces it.
        Err(ProbeError::Gone(error)) => {
            log::debug!(target: "terminal", "no terminal host answers at {}: {error}", socket.display());
            return None;
        }
        Err(ProbeError::Refused(reason)) => {
            let why = reason.clone();
            return cannot_ask(LegacyStatus::Refused { reason }, &why);
        }
        Err(ProbeError::Failed(reason)) => {
            let why = reason.clone();
            return cannot_ask(LegacyStatus::Failed { reason }, &why);
        }
    };
    let mut sessions = hello.sessions;
    if sessions == 0 {
        let retired = probe(socket, Request::Retire, patience.hello).and_then(|value| {
            serde_json::from_value::<Retired>(value).map_err(|e| ProbeError::Failed(e.to_string()))
        });
        match retired {
            Ok(Retired { retired: true, .. }) => {
                log::info!(target: "terminal", "an idle terminal host of protocol {protocol} (build {}) was asked to exit", hello.build);
                return None;
            }
            Ok(retired) => sessions = retired.sessions,
            Err(error) => {
                log::warn!(target: "terminal", "an idle terminal host of protocol {protocol} did not retire: {error}");
            }
        }
        if sessions == 0 {
            return None;
        }
    }
    // Asked before the note: what it promises depends on whether the sessions
    // could be listed (and so are in Sessions).
    let status = legacy::inspect_with(dir, protocol, patience.list);
    match &status {
        LegacyStatus::Unreachable { .. } => return None,
        LegacyStatus::Refused { reason } | LegacyStatus::Failed { reason } => {
            let why = reason.clone();
            return cannot_ask(status, &why);
        }
        LegacyStatus::Listed { .. } | LegacyStatus::NoCompat => {}
    }
    let listed = matches!(status, LegacyStatus::Listed { .. });
    let note = skew(current, protocol, &hello, sessions, listed);
    Some((status, note))
}
