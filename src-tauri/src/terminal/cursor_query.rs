// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The program's cursor-position request (DSR 6, `ESC [ 6 n`), and who answers it.
//!
//! A terminal answers `ESC [ 6 n` with where its cursor is (`ESC [ row ; col R`).
//! A view (xterm.js in the page) does that itself. A session that no view is
//! shown has nothing to answer it, and a program that waits for the answer
//! waits for good: ConPTY asks once when its console inherits the cursor, and
//! an inbox conhost holds the shell until it is answered (CI run 46911717935:
//! "shell exit status Ok(None) ... cursor position requested true"). So the
//! reader answers every request that reached no view, with the home position,
//! and leaves each one a view was shown to that view: exactly one answer either
//! way.
//!
//! Whether a request reached a view is decided per output message, so a
//! request must never straddle two messages. [`RequestCut`] holds back a
//! trailing partial request (at most three bytes) until the bytes after it are
//! read, and cuts a message that would be too long before a request, not
//! inside one. A replay to a view that takes a session over carries none of
//! the queries it holds, this request or any other a view answers
//! ([`without_queries`]): each was answered when it was printed.
//!
//! A closing (dead) session refuses its view's input, answers included: the
//! write path checks the session's `dead` flag first (`engine_write_pty_bytes_with_origin`
//! off Unix, `input::write` on Unix). And conhost
//! cannot close while it waits for one: its wait holds the console lock that
//! its own close takes (microsoft/terminal `VtIo::StartIfNeeded` and
//! `VtIo::SendCloseEvent`), so a Close that lands after the request and before
//! the view's answer never finishes. [`ConsoleWait`] keeps, from the program's
//! own output, whether requests a view was shown may still be waiting; the
//! close answers those, and from then on the reader answers every request
//! itself, a closing session included.
use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The cursor-position request.
pub(super) const REQUEST: &[u8] = b"\x1b[6n";

/// The answer when there is no screen to read a position from: row 1, column
/// 1, the only position a terminal that has drawn nothing can be at.
pub(super) const HOME_REPORT: &[u8] = b"\x1b[1;1R";

/// How many requests `bytes` holds. `REQUEST` cannot overlap itself (its
/// only `ESC` is its first byte), so every match is a separate request.
pub(super) fn count(bytes: &[u8]) -> usize {
    bytes
        .windows(REQUEST.len())
        .filter(|window| *window == REQUEST)
        .count()
}

/// What is written back for `requests` answered with no screen to read: one
/// home report each. `None` when there are none.
pub(super) fn report_for(requests: usize) -> Option<Vec<u8>> {
    (requests > 0).then(|| HOME_REPORT.repeat(requests))
}

/// How many requests `message` ends with: those with nothing printed after
/// them, which the program may still be waiting on.
fn trailing(message: &[u8]) -> usize {
    let mut rest = message;
    let mut requests = 0;
    while let Some(before) = rest.strip_suffix(REQUEST) {
        requests += 1;
        rest = before;
    }
    requests
}

/// The ledger bit that says the session has begun to close.
const CLOSED: usize = 1 << (usize::BITS - 1);

/// How many requests a view was shown that the program may still be waiting
/// on, and whether the session has begun to close; one per session, shared by
/// its reader and its close.
///
/// Read from the program's output, never from what is typed: a key can encode
/// exactly like a report (xterm sends Shift+F3 as `ESC [ 1 ; 2 R`), so input
/// cannot tell an answer from a keystroke. A program waiting on an answer
/// prints nothing until it has one (conhost waits holding the console lock, so
/// it cannot even paint), so the requests a message ends with may still be
/// waiting, and any output after them says they were answered. Read from
/// microsoft/terminal's `VtIo::StartIfNeeded`: 1.15 to 1.21, whose wait has no
/// time limit, write the request alone and flush it before waiting; 1.22 and
/// later write DA1 and mode sets after it in the same flush, but wait at most
/// 3 s (1 s on main) with the lock suspended, so their request cannot hold a
/// close and is rightly left to that timeout.
///
/// Each request is answered once: by the view it was shown to, by the close
/// (which takes what may still be waiting, [`close`]), or by the reader (a
/// request no view was shown, or one that reaches the session after its close
/// began). The one overlap left: a view's answer the program has taken but
/// printed nothing after yet when the close begins is answered again, into a
/// console that is closing.
///
/// [`close`]: Self::close
#[derive(Default)]
pub(super) struct ConsoleWait(AtomicUsize);

impl ConsoleWait {
    /// Before `message` goes to a view that answers: whether that view is to
    /// answer its requests, and if so the ones it ends with are now waiting on
    /// the view. `false` once the session is closing: its view's answers
    /// would be refused, so the reader answers.
    pub(super) fn expect(&self, message: &[u8]) -> bool {
        let waiting = trailing(message);
        self.update(|_| waiting)
    }

    /// The program printed something no view that answers was shown: nothing
    /// it printed before is still waiting on a view.
    pub(super) fn printed(&self) {
        self.update(|_| 0);
    }

    /// A message [`expect`](Self::expect) passed did not reach the view after
    /// all: how many of its requests the reader answers. All of them, less
    /// what the close already took if it has begun.
    pub(super) fn withdraw(&self, message: &[u8]) -> usize {
        if self.update(|_| 0) {
            count(message)
        } else {
            count(message) - trailing(message)
        }
    }

    /// The session closes: how many requests a view was shown that the
    /// program may still be waiting on, which the caller answers. Only the
    /// first call has any.
    pub(super) fn close(&self) -> usize {
        self.0.swap(CLOSED, Ordering::SeqCst) & !CLOSED
    }

    /// Sets the count to `next` of it unless the session is closing.
    fn update(&self, next: impl Fn(usize) -> usize) -> bool {
        self.0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                (state & CLOSED == 0).then(|| next(state).min(CLOSED - 1))
            })
            .is_ok()
    }
}

/// How a sequence a view may answer begins.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Intro {
    Csi,
    Dcs,
    Osc,
}

/// The introducer at `at`, if one is there, and its length: 7-bit (`ESC [`,
/// `ESC P`, `ESC ]`) or the UTF-8 form of its C1 control (U+009B, U+0090,
/// U+009D), which the view decodes before it parses.
fn intro_at(bytes: &[u8], at: usize) -> Option<Intro> {
    let kind = match (bytes.get(at), bytes.get(at + 1)) {
        (Some(0x1b), Some(b'[')) | (Some(0xc2), Some(0x9b)) => Intro::Csi,
        (Some(0x1b), Some(b'P')) | (Some(0xc2), Some(0x90)) => Intro::Dcs,
        (Some(0x1b), Some(b']')) | (Some(0xc2), Some(0x9d)) => Intro::Osc,
        _ => return None,
    };
    Some(kind)
}

/// Whether the byte at `at` ends a sequence in progress: `ESC`, `CAN`, `SUB`
/// or a C1 control.
fn interrupts(bytes: &[u8], at: usize) -> bool {
    match bytes[at] {
        0x1b | 0x18 | 0x1a => true,
        0xc2 => matches!(bytes.get(at + 1), Some(0x80..=0x9f)),
        _ => false,
    }
}

/// What parsing one sequence found.
enum Parsed {
    /// A query, ending before this index.
    Query(usize),
    /// Some other whole sequence, ending before this index.
    Other(usize),
    /// Cut short by the byte at this index, which is read again.
    Interrupted(usize),
    /// The bytes ran out inside it.
    Unfinished,
}

/// Whether a CSI is one xterm.js answers (6.1 `InputHandler`): DSR 5 and 6
/// and every `CSI ? n` (`?6n` DECXCPR, `?996n` colour scheme), DA1, DA2 and
/// DA3, XTVERSION, DECRQM in both forms, the window reports, and the kitty
/// keyboard query.
fn csi_is_query(prefix: Option<u8>, first: u32, intermediates: &[u8], last: u8) -> bool {
    match (prefix, intermediates, last) {
        (None, [], b'n') => matches!(first, 5 | 6),
        (Some(b'?'), [], b'n') => true,
        (None | Some(b'>' | b'='), [], b'c') => true,
        (Some(b'>'), [], b'q') => true,
        (None | Some(b'?'), [b'$'], b'p') => true,
        (None, [], b't') => matches!(first, 11 | 13 | 14 | 15 | 16 | 18 | 19 | 20 | 21),
        (Some(b'?'), [], b'u') => true,
        _ => false,
    }
}

/// Parses the CSI whose parameters begin at `body`. The C0 controls inside
/// it the view executes in place and goes on.
fn csi(bytes: &[u8], body: usize) -> Parsed {
    let (mut prefix, mut first, mut separated, mut ignored) = (None, 0u32, false, false);
    let mut intermediates = Vec::new();
    let mut leading = true;
    for at in body..bytes.len() {
        if interrupts(bytes, at) {
            return Parsed::Interrupted(at);
        }
        let byte = bytes[at];
        match byte {
            0x00..=0x1f | 0x7f => continue,
            b'0'..=b'9' => {
                if !separated {
                    first = first
                        .saturating_mul(10)
                        .saturating_add(u32::from(byte - b'0'));
                }
            }
            b':' | b';' => separated = true,
            b'<'..=b'?' => {
                if leading {
                    prefix = Some(byte);
                } else {
                    ignored = true;
                }
            }
            0x20..=0x2f => intermediates.push(byte),
            0x40..=0x7e => {
                let end = at + 1;
                return if !ignored && csi_is_query(prefix, first, &intermediates, byte) {
                    Parsed::Query(end)
                } else {
                    Parsed::Other(end)
                };
            }
            _ => return Parsed::Interrupted(at),
        }
        if !intermediates.is_empty() && (0x30..=0x3f).contains(&byte) {
            ignored = true;
        }
        leading = false;
    }
    Parsed::Unfinished
}

/// Whether a DCS or OSC string is a query xterm.js answers: DECRQSS
/// (`DCS $ q … ST`), or an OSC 4 or 10 to 19 colour query (a `?` for a
/// colour).
fn string_is_query(intro: Intro, data: &[u8]) -> bool {
    let number_end = data
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(data.len());
    match intro {
        Intro::Dcs => data[number_end..].starts_with(b"$q") || data.starts_with(b"$q"),
        Intro::Osc => {
            let number = std::str::from_utf8(&data[..number_end])
                .ok()
                .and_then(|digits| digits.parse::<u32>().ok());
            matches!(number, Some(4 | 10..=19)) && data.contains(&b'?')
        }
        Intro::Csi => false,
    }
}

/// Parses the DCS or OSC string whose data begins at `body`, to its
/// terminator: ST (`ESC \\`, U+009C), BEL for an OSC, or an `ESC` that
/// starts something else (the view ends the string there).
fn string(bytes: &[u8], body: usize, intro: Intro) -> Parsed {
    for at in body..bytes.len() {
        let end = match (bytes[at], bytes.get(at + 1)) {
            (0x07, _) if intro == Intro::Osc => at + 1,
            (0x1b, Some(b'\\')) | (0xc2, Some(0x9c)) => at + 2,
            (0x1b, Some(_)) => at,
            (0x1b, None) => return Parsed::Unfinished,
            (0x18 | 0x1a, _) => return Parsed::Interrupted(at),
            (0xc2, Some(0x80..=0x9f)) => return Parsed::Interrupted(at),
            _ => continue,
        };
        return if string_is_query(intro, &bytes[body..at]) {
            Parsed::Query(end)
        } else {
            Parsed::Other(end)
        };
    }
    Parsed::Unfinished
}

/// Every query in `bytes` a view would answer, as `(start, end, csi)`, parsed
/// as the view parses from where it starts.
fn queries(bytes: &[u8]) -> Vec<(usize, usize, bool)> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let Some(intro) = intro_at(bytes, at) else {
            at += 1;
            continue;
        };
        let parsed = match intro {
            Intro::Csi => csi(bytes, at + 2),
            Intro::Dcs | Intro::Osc => string(bytes, at + 2, intro),
        };
        at = match parsed {
            Parsed::Query(end) => {
                found.push((at, end, intro == Intro::Csi));
                end
            }
            Parsed::Other(end) => end,
            Parsed::Interrupted(next) => next.max(at + 1),
            Parsed::Unfinished => break,
        };
    }
    found
}

/// `bytes` with no query a view would answer left in it, for a replay to a
/// view taking a session over: whoever was shown each query when it was
/// printed, or the reader, has answered it, and a second answer would reach
/// the program as typed input. That is every query xterm.js answers, not only
/// this module's request (`ESC [ 5 n`, `ESC [ ? 6 n`, DA, DECRQM, DECRQSS, the
/// colour queries…, 7-bit or C1).
///
/// Each one is rewritten in place as `ESC [ 0 … 0 n` (DSR 0, which no
/// terminal answers: xterm.js `deviceStatus` answers 5 and 6 only) of the
/// same length, keeping the C0 controls the view executes inside a CSI where
/// they were. Cutting it out would join what was around it (`ESC [` + a
/// request + `6 n` is a request again); rewritten, every sequence still ends
/// where it did and the rest parses as before.
pub(super) fn without_queries(bytes: &[u8]) -> Cow<'_, [u8]> {
    let found = queries(bytes);
    if found.is_empty() {
        return Cow::Borrowed(bytes);
    }
    let mut out = bytes.to_vec();
    for (start, end, csi) in found {
        let span = &mut out[start..end];
        let slots: Vec<usize> = (0..span.len())
            .filter(|&at| at < 2 || !(csi && (span[at] < 0x20 || span[at] == 0x7f)))
            .collect();
        // A query spans at least its two-byte introducer and a final byte
        // that is not a C0 control, so it always has these three slots.
        let [first, second, middle @ .., last] = slots.as_slice() else {
            continue;
        };
        span[*first] = 0x1b;
        span[*second] = b'[';
        for &at in middle {
            span[at] = b'0';
        }
        span[*last] = b'n';
    }
    Cow::Owned(out)
}

/// How many of `bytes`' last bytes begin a request that has not finished:
/// `ESC`, `ESC [` or `ESC [ 6`, so 0 to 3.
fn unfinished_tail(bytes: &[u8]) -> usize {
    (1..REQUEST.len())
        .rev()
        .find(|&len| bytes.ends_with(&REQUEST[..len]))
        .unwrap_or(0)
}

/// Cuts a session's output into messages that never split a request.
#[derive(Default)]
pub(super) struct RequestCut {
    /// The unfinished request the last call ended with; at most three bytes.
    held: Vec<u8>,
}

impl RequestCut {
    /// The messages to route for `data`, after what the last call held back:
    /// each at most `limit` bytes, none ending inside a request. An unfinished
    /// request at the end is held for the next call (or [`finish`]).
    ///
    /// `limit` must leave room for a whole request.
    ///
    /// [`finish`]: Self::finish
    pub(super) fn messages(&mut self, data: &[u8], limit: usize) -> Vec<Vec<u8>> {
        assert!(limit >= REQUEST.len(), "a message limit below one request");
        let mut whole = std::mem::take(&mut self.held);
        whole.extend_from_slice(data);
        let unfinished = unfinished_tail(&whole);
        self.held = whole.split_off(whole.len() - unfinished);
        let mut out = Vec::new();
        let mut rest = whole.as_slice();
        while rest.len() > limit {
            // Back off a request that would straddle the cut.
            let straddling = (1..REQUEST.len())
                .find(|&back| rest[limit - back..].starts_with(REQUEST))
                .unwrap_or(0);
            let (head, tail) = rest.split_at(limit - straddling);
            out.push(head.to_vec());
            rest = tail;
        }
        if !rest.is_empty() {
            out.push(rest.to_vec());
        }
        out
    }

    /// What is still held back, at the end of the output.
    pub(super) fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program's output, its requests in awkward places: first, last,
    /// back to back, beside other escapes and beside a lone `ESC [` that never
    /// becomes one.
    fn stream() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(REQUEST);
        out.extend_from_slice(b"prompt \x1b[1mbold\x1b[0m ");
        out.extend_from_slice(REQUEST);
        out.extend_from_slice(REQUEST);
        out.extend_from_slice(b" \x1b[6 not one \x1b[ \x1b");
        out.extend_from_slice(b"[60n \x1b[?6n tail ");
        out.extend_from_slice(REQUEST);
        out
    }

    /// How one run of [`run`] treats the views and the close.
    #[derive(Clone, Copy)]
    struct Views<'a> {
        /// Whether message `index` goes to a view that answers.
        shown: &'a dyn Fn(usize) -> bool,
        /// Whether a message sent to that view arrives (a page that is gone
        /// does not take it).
        arrives: &'a dyn Fn(usize) -> bool,
        /// The session's close begins before this message, if any (and at the
        /// end otherwise).
        close_before: Option<usize>,
        /// The view answers each message as it arrives, or only at the end:
        /// before the close (`Some(true)`) or after it (`Some(false)`, when a
        /// closing session refuses the answer).
        late: Option<bool>,
    }

    /// Who answered one request, and whether the program could still have
    /// been waiting on it when the close began.
    #[derive(Clone, Debug, Default)]
    struct Request {
        view: usize,
        reader: usize,
        close: usize,
        /// The view's answer came after the close began and was refused.
        refused: bool,
        /// Something has been printed after it.
        followed: bool,
        /// Nothing had been printed after it when the close began: the
        /// program could still have been waiting on it.
        waiting_at_close: bool,
    }

    /// Feeds `stream` through a cut in reads of `sizes` (cycled), routing each
    /// message as the reader does with a real [`ConsoleWait`], the views and
    /// the close as `views` says. Returns each request's answers and every
    /// byte routed, in order.
    fn run(
        stream: &[u8],
        sizes: &[usize],
        limit: usize,
        views: Views<'_>,
    ) -> (Vec<Request>, Vec<u8>) {
        let mut cut = RequestCut::default();
        let wait = ConsoleWait::default();
        let mut requests: Vec<Request> = Vec::new();
        let mut routed = Vec::new();
        let mut closed = false;
        // The requests the view holds and has not answered.
        let mut held: Vec<usize> = Vec::new();
        // The last message a view was to answer: its request ids.
        let mut last_shown: Vec<usize> = Vec::new();
        let mut index = 0;
        let close = |requests: &mut Vec<Request>, last_shown: &[usize], closed: &mut bool| {
            for request in requests.iter_mut() {
                request.waiting_at_close = !request.followed;
            }
            let taken = wait.close();
            assert!(taken <= last_shown.len());
            for &id in &last_shown[last_shown.len() - taken..] {
                requests[id].close += 1;
            }
            *closed = true;
        };
        let answer_held = |requests: &mut Vec<Request>, held: &mut Vec<usize>, closed: bool| {
            for id in held.drain(..) {
                if closed {
                    requests[id].refused = true;
                } else {
                    requests[id].view += 1;
                }
            }
        };
        let mut route = |message: Vec<u8>,
                         index: &mut usize,
                         requests: &mut Vec<Request>,
                         held: &mut Vec<usize>,
                         last_shown: &mut Vec<usize>,
                         closed: &mut bool| {
            assert!(message.len() <= limit, "a message over the limit");
            if views.close_before == Some(*index) {
                close(requests, last_shown, closed);
            }
            // Whatever was printed before this is followed by it.
            for request in requests.iter_mut() {
                request.followed = true;
            }
            let first = requests.len();
            let ids: Vec<usize> = (first..first + count(&message)).collect();
            requests.resize(first + ids.len(), Request::default());
            // Within the message, a request with output after it is followed.
            for &id in &ids[..ids.len() - trailing(&message)] {
                requests[id].followed = true;
            }
            for &id in &ids[ids.len() - trailing(&message)..] {
                requests[id].followed = false;
            }
            wait.printed();
            if (views.shown)(*index) && wait.expect(&message) {
                *last_shown = ids.clone();
                if (views.arrives)(*index) {
                    held.extend(&ids);
                } else {
                    let reader = wait.withdraw(&message);
                    for &id in &ids[..reader] {
                        requests[id].reader += 1;
                    }
                }
            } else {
                for &id in &ids {
                    requests[id].reader += 1;
                }
            }
            if views.late.is_none() {
                answer_held(requests, held, *closed);
            }
            *index += 1;
            routed.extend_from_slice(&message);
        };
        let mut at = 0;
        for size in sizes.iter().cycle() {
            if at >= stream.len() {
                break;
            }
            let end = (at + size).min(stream.len());
            for message in cut.messages(&stream[at..end], limit) {
                route(
                    message,
                    &mut index,
                    &mut requests,
                    &mut held,
                    &mut last_shown,
                    &mut closed,
                );
            }
            at = end;
        }
        let rest = cut.finish();
        if !rest.is_empty() {
            route(
                rest,
                &mut index,
                &mut requests,
                &mut held,
                &mut last_shown,
                &mut closed,
            );
        }
        if views.late == Some(true) {
            answer_held(&mut requests, &mut held, closed);
        }
        if !closed {
            close(&mut requests, &last_shown, &mut closed);
        }
        answer_held(&mut requests, &mut held, closed);
        (requests, routed)
    }

    #[test]
    fn requests_are_counted_whole_and_only_whole() {
        assert_eq!(count(&stream()), 4);
        assert_eq!(count(b"\x1b[6"), 0);
        assert_eq!(count(b"\x1b[?6n\x1b[16n\x1b[60n"), 0);
        assert_eq!(count(&REQUEST.repeat(3)), 3);
        assert_eq!(trailing(&stream()), 1);
        assert_eq!(trailing(&REQUEST.repeat(2)), 2);
        assert_eq!(trailing(b"\x1b[6nx"), 0);
    }

    #[test]
    fn a_request_answered_with_no_screen_gets_the_home_position_once() {
        assert_eq!(report_for(1).as_deref(), Some(HOME_REPORT));
        assert_eq!(report_for(2), Some(HOME_REPORT.repeat(2)));
        assert_eq!(report_for(0), None);
    }

    /// The three ways a request can be answered, in every order against the
    /// close.
    #[test]
    fn the_view_the_close_and_the_reader_answer_each_waiting_request_once() {
        let asked = [b"prompt".as_slice(), REQUEST].concat();
        // The program printed after the request: its view answered it, and
        // the close has nothing to answer.
        let wait = ConsoleWait::default();
        assert!(wait.expect(&asked));
        wait.printed();
        assert_eq!(wait.close(), 0);

        // Nothing after it: the close answers it, once.
        let wait = ConsoleWait::default();
        assert!(wait.expect(&asked));
        assert_eq!(wait.close(), 1);
        assert_eq!(wait.close(), 0, "a second close answers nothing more");
        // A request that reaches the session after its close is the reader's.
        assert!(!wait.expect(REQUEST));

        // A message that never reached its view goes back to the reader,
        // less what the close already took.
        let wait = ConsoleWait::default();
        assert!(wait.expect(&asked));
        assert_eq!(wait.withdraw(&asked), 1);
        assert_eq!(wait.close(), 0);
        let wait = ConsoleWait::default();
        let both = [REQUEST, b"x", REQUEST].concat();
        assert!(wait.expect(&both));
        assert_eq!(wait.close(), 1);
        assert_eq!(wait.withdraw(&both), 1, "the one the close did not take");
    }

    /// What each conhost prints around its request, read from
    /// microsoft/terminal's `VtIo::StartIfNeeded`. 1.15 to 1.21 write the
    /// request alone (`VtEngine::RequestCursor`: `ESC [ 6 n`, then flush) and
    /// then wait, holding the console lock, with no time limit: nothing can
    /// follow it until it is answered, so the close answers it. 1.22 and later
    /// write it with DA1 and two mode sets in one flush and wait at most 3 s
    /// (1 s on main) with the lock suspended: those cannot hang a close, and
    /// the bytes after the request rightly leave it to that timeout.
    #[test]
    fn each_conhosts_request_is_answered_at_the_close_only_where_it_can_hang() {
        let waits_for_good = REQUEST;
        let wait = ConsoleWait::default();
        assert!(wait.expect(waits_for_good));
        assert_eq!(wait.close(), 1);

        let waits_three_seconds = [REQUEST, b"\x1b[c\x1b[?1004h\x1b[?9001h"].concat();
        let wait = ConsoleWait::default();
        assert!(wait.expect(&waits_three_seconds));
        assert_eq!(wait.close(), 0);
    }

    /// Every way of splitting the output into reads, every pattern of a view
    /// being there and taking the message or not, every point the close can
    /// begin at, and the view answering at once or late: no byte is lost or
    /// reordered, no message is over the limit, and each request is answered
    /// exactly once, but for the two cases the design leaves:
    ///
    /// - a view's answer refused after the close began, to a request the
    ///   program printed after (so was not waiting on), stays unanswered;
    /// - a view's answer to a request nothing was printed after when the
    ///   close began is answered again by the close (into a closing console).
    #[test]
    fn split_reads_views_and_a_close_answer_every_waiting_request_once() {
        let stream = stream();
        let shown: [&dyn Fn(usize) -> bool; 4] =
            [&|_| false, &|_| true, &|index| index % 2 == 0, &|index| {
                index % 3 == 1
            }];
        let arrives: [&dyn Fn(usize) -> bool; 2] = [&|_| true, &|index| index % 4 != 3];
        for first in 1..=stream.len() {
            for second in [1, 2, 3, 5, 64] {
                for limit in [REQUEST.len(), 5, 7, 64] {
                    for shown in shown {
                        for arrives in arrives {
                            for close_before in [None, Some(0), Some(1), Some(3)] {
                                for late in [None, Some(true), Some(false)] {
                                    let views = Views {
                                        shown,
                                        arrives,
                                        close_before,
                                        late,
                                    };
                                    let (requests, routed) =
                                        run(&stream, &[first, second], limit, views);
                                    let case = format!(
                                        "reads {first},{second} limit {limit} close {close_before:?} late {late:?}"
                                    );
                                    assert_eq!(routed, stream, "{case}");
                                    assert_eq!(requests.len(), count(&stream), "{case}");
                                    for (id, request) in requests.iter().enumerate() {
                                        let answers = request.view + request.reader + request.close;
                                        let expected =
                                            if request.refused && !request.waiting_at_close {
                                                0
                                            } else if request.view == 1
                                                && request.close == 1
                                                && request.waiting_at_close
                                            {
                                                2
                                            } else {
                                                1
                                            };
                                        assert_eq!(
                                            answers, expected,
                                            "{case}: request {id} {request:?}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// The cut never holds more than an unfinished request, so nothing a
    /// program printed waits behind it for longer than its next output.
    #[test]
    fn only_an_unfinished_request_is_held_back() {
        let mut cut = RequestCut::default();
        assert!(cut.messages(b"\x1b", 64).is_empty());
        assert!(cut.messages(b"[", 64).is_empty());
        assert!(cut.messages(b"6", 64).is_empty());
        assert_eq!(cut.messages(b"n!", 64), vec![b"\x1b[6n!".to_vec()]);
        assert_eq!(cut.messages(b"abc\x1b[", 64), vec![b"abc".to_vec()]);
        assert_eq!(cut.messages(b"1m", 64), vec![b"\x1b[1m".to_vec()]);
        assert_eq!(cut.messages(b"x\x1b", 64), vec![b"x".to_vec()]);
        assert_eq!(cut.finish(), b"\x1b".to_vec());
        assert!(cut.finish().is_empty());
    }

    #[test]
    fn a_replay_neuters_requests_and_keeps_everything_else() {
        let stream = stream();
        let replayed = without_queries(&stream);
        assert_eq!(count(&replayed), 0);
        assert_eq!(replayed.len(), stream.len());
        let neutered = b"\x1b[0n";
        let mut expected = Vec::new();
        expected.extend_from_slice(neutered);
        expected.extend_from_slice(b"prompt \x1b[1mbold\x1b[0m ");
        expected.extend_from_slice(neutered);
        expected.extend_from_slice(neutered);
        expected.extend_from_slice(b" \x1b[6 not one \x1b[ \x1b[60n \x1b[?6n tail ");
        expected.extend_from_slice(neutered);
        // `ESC [ ? 6 n` is a query too (DECXCPR), and goes the same way.
        let expected = [&expected[..expected.len() - 16], b" \x1b[00n tail \x1b[0n"].concat();
        assert_eq!(
            String::from_utf8_lossy(&replayed),
            String::from_utf8_lossy(&expected)
        );
        assert!(matches!(without_queries(b"plain"), Cow::Borrowed(_)));
    }

    /// Cutting a request out of `ESC [` + request + `6 n` joined the two
    /// halves into a new request, which a view taking the session over would
    /// answer.
    #[test]
    fn a_replay_never_joins_what_was_around_a_request_into_a_new_one() {
        for crafted in [
            [b"\x1b[".as_slice(), REQUEST, b"6n"].concat(),
            [b"\x1b[\x1b[".as_slice(), REQUEST, b"6n6n"].concat(),
            [b"\x1b".as_slice(), REQUEST, b"[6n"].concat(),
            [b"\x1b[6".as_slice(), REQUEST, b"n"].concat(),
        ] {
            let replayed = without_queries(&crafted);
            assert_eq!(count(&replayed), 0, "{crafted:?} became {replayed:?}");
            assert!(queries(&replayed).is_empty(), "{replayed:?}");
            assert_eq!(replayed.len(), crafted.len());
        }
    }

    /// Every query xterm.js answers, 7-bit and C1, is neutered in a replay,
    /// to exactly the bytes a view parses as DSR 0 (no answer), with the C0
    /// controls a CSI carries kept where they were; the reviewer named
    /// `ESC [ ? 6 n`, `ESC [ 5 n` and C1 CSI `6 n`.
    #[test]
    fn a_replay_neuters_every_query_a_view_answers() {
        for (query, neutered) in [
            (&b"\x1b[5n"[..], &b"\x1b[0n"[..]),
            (b"\x1b[6n", b"\x1b[0n"),
            (b"\x1b[?6n", b"\x1b[00n"),
            (b"\x1b[?996n", b"\x1b[0000n"),
            (b"\xc2\x9b6n", b"\x1b[0n"),
            (b"\xc2\x9b?6n", b"\x1b[00n"),
            (b"\x1b[c", b"\x1b[n"),
            (b"\x1b[0c", b"\x1b[0n"),
            (b"\x1b[>c", b"\x1b[0n"),
            (b"\x1b[=c", b"\x1b[0n"),
            (b"\x1b[>0q", b"\x1b[00n"),
            (b"\x1b[2$p", b"\x1b[00n"),
            (b"\x1b[?25$p", b"\x1b[0000n"),
            (b"\x1b[14t", b"\x1b[00n"),
            (b"\x1b[16t", b"\x1b[00n"),
            (b"\x1b[18t", b"\x1b[00n"),
            (b"\x1b[?u", b"\x1b[0n"),
            (b"\x1bP$qm\x1b\\", b"\x1b[0000n"),
            (b"\xc2\x90$qr\xc2\x9c", b"\x1b[0000n"),
            (b"\x1b]10;?\x07", b"\x1b[0000n"),
            (b"\x1b]11;?\x1b\\", b"\x1b[00000n"),
            (b"\x1b]4;1;?\x07", b"\x1b[00000n"),
            (b"\xc2\x9d12;?\x07", b"\x1b[0000n"),
            (b"\x1b[\n6n", b"\x1b[\n0n"),
            (b"\x1b[?\r6\x00n", b"\x1b[0\r0\x00n"),
        ] {
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            assert_eq!(
                queries(query).len(),
                1,
                "{:?} is not seen as a query",
                text(query)
            );
            let replayed = without_queries(query);
            assert_eq!(text(&replayed), text(neutered), "{:?}", text(query));
            assert!(queries(&replayed).is_empty());
            // Around text, the rest is untouched.
            let framed = [b"a\x1b[1m".as_slice(), query, b"z"].concat();
            let replayed = without_queries(&framed);
            assert_eq!(&replayed[..5], b"a\x1b[1m");
            assert_eq!(replayed.last(), Some(&b'z'));
        }
    }

    /// What is not a query stays byte for byte, so a replay paints as before.
    #[test]
    fn a_replay_leaves_everything_that_is_not_a_query() {
        for plain in [
            &b"\x1b[1;31mred\x1b[0m"[..],
            b"\x1b[?25h\x1b[?1049l",
            b"\x1b[22;0t\x1b[23;0t",
            b"\x1b]0;a title?\x07",
            b"\x1b]10;#ffffff\x07",
            b"\x1b]8;;https://x.test/?q=1\x1b\\link\x1b]8;;\x1b\\",
            b"\x1bP1;1|17/ab\x1b\\",
            b"\x1b[0n\x1b[1n\x1b[3n",
            b"\x1b[6",
            b"\x1b[\x186n",
            "caf\u{e9} \u{2603}".as_bytes(),
        ] {
            assert!(
                queries(plain).is_empty(),
                "{:?}",
                String::from_utf8_lossy(plain)
            );
            assert!(matches!(without_queries(plain), Cow::Borrowed(_)));
        }
    }
}
