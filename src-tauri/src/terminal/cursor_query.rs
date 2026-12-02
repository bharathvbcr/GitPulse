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
//! inside one. A replay to a view that takes a session over drops the requests
//! it holds ([`without_requests`]): each was answered when it was printed.
//!
//! A closing session refuses its view's input, answers included, and conhost
//! cannot close while it waits for one: its wait holds the console lock that
//! its own close takes (microsoft/terminal `VtIo::StartIfNeeded` and
//! `VtIo::SendCloseEvent`), so a Close that lands after the request and before
//! the view's answer never finishes. [`ViewAnswers`] counts the requests views
//! were shown and have not answered; the close answers those, and from then on
//! the reader answers every request itself, a closing session included.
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

/// How many cursor-position reports (`ESC [ row ; col R`) `bytes` holds: what
/// a view writes back for a request.
pub(super) fn reports(bytes: &[u8]) -> usize {
    let mut found = 0;
    let mut rest = bytes;
    while let Some(at) = rest.windows(2).position(|window| window == b"\x1b[") {
        rest = &rest[at + 2..];
        let row = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if row == 0 || rest.get(row) != Some(&b';') {
            continue;
        }
        let after = &rest[row + 1..];
        let col = after
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if col > 0 && after.get(col) == Some(&b'R') {
            found += 1;
            rest = &after[col + 1..];
        }
    }
    found
}

/// The ledger bit that says the session has begun to close.
const CLOSED: usize = 1 << (usize::BITS - 1);

/// The requests a session's views were shown and have not answered yet, and
/// whether the session has begun to close; one per session, shared by its
/// reader, its input path and its close.
///
/// Each request is answered once, by whichever gets there first: the view
/// (counted out by [`answered`]), the close (which takes what is still
/// counted, [`close`]), or the reader (a request no view was shown, or one
/// that reaches the session after its close began). A count that goes wrong
/// errs toward one more answer at the close, never toward none: a report the
/// ledger did not expect is not counted below zero.
///
/// [`answered`]: Self::answered
/// [`close`]: Self::close
#[derive(Default)]
pub(super) struct ViewAnswers(AtomicUsize);

impl ViewAnswers {
    /// Before a message holding `requests` goes to a view that answers:
    /// whether that view is to answer them. `false` once the session is
    /// closing: its view's answers would be refused, so the reader answers.
    pub(super) fn expect(&self, requests: usize) -> bool {
        self.update(|count| (count + requests).min(CLOSED - 1))
    }

    /// A message [`expect`](Self::expect) counted did not reach the view after
    /// all: how many of its requests the reader answers. None when the close
    /// has begun, which took them with the rest.
    pub(super) fn withdraw(&self, requests: usize) -> usize {
        if self.update(|count| count - requests.min(count)) {
            requests
        } else {
            0
        }
    }

    /// The view's input holds `reports` answers: whether it may be written.
    /// `false` once the session is closing, whose close answered them.
    pub(super) fn answered(&self, reports: usize) -> bool {
        reports == 0 || self.update(|count| count - reports.min(count))
    }

    /// The session closes: the requests views were shown and have not
    /// answered, which the caller answers. Only the first call has any. Only
    /// ConPTY's close waits for an answer, so only Windows calls this.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn close(&self) -> usize {
        self.0.swap(CLOSED, Ordering::SeqCst) & !CLOSED
    }

    /// Applies `change` to the count unless the session is closing.
    fn update(&self, change: impl Fn(usize) -> usize) -> bool {
        self.0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                (state & CLOSED == 0).then(|| change(state))
            })
            .is_ok()
    }
}

/// `bytes` without the requests in it, for a replay to a view taking a
/// session over: whoever was shown each request when it was printed, or the
/// reader, has answered it, and a second answer would reach the program as
/// typed input.
pub(super) fn without_requests(bytes: &[u8]) -> Cow<'_, [u8]> {
    if count(bytes) == 0 {
        return Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(at) = rest
        .windows(REQUEST.len())
        .position(|window| window == REQUEST)
    {
        out.extend_from_slice(&rest[..at]);
        rest = &rest[at + REQUEST.len()..];
    }
    out.extend_from_slice(rest);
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

    /// Who answered a stream's requests.
    #[derive(Debug, Default)]
    struct Answers {
        views: usize,
        reader: usize,
        close: usize,
    }

    /// How the views behave in one run of [`run`].
    #[derive(Clone, Copy)]
    struct Views<'a> {
        /// Whether message `index` goes to a view that answers.
        shown: &'a dyn Fn(usize) -> bool,
        /// Whether a message sent to that view arrives (a page that is gone
        /// does not take it).
        arrives: &'a dyn Fn(usize) -> bool,
        /// The session's close begins before this message, if any.
        close_before: Option<usize>,
        /// The view answers each message as it arrives, or only at the end:
        /// before the close (`Some(true)`) or after it (`Some(false)`).
        late: Option<bool>,
    }

    /// Feeds `stream` through a cut in reads of `sizes` (cycled), routing each
    /// message as the reader does, with the views and the close as `views`
    /// says, and returns who answered and every byte routed, in order.
    fn run(stream: &[u8], sizes: &[usize], limit: usize, views: Views<'_>) -> (Answers, Vec<u8>) {
        let mut cut = RequestCut::default();
        let ledger = ViewAnswers::default();
        let mut answers = Answers::default();
        let mut routed = Vec::new();
        // Requests the view holds and has not answered.
        let mut unanswered = 0;
        let mut index = 0;
        let view_answers = |unanswered: &mut usize, answers: &mut Answers| {
            if ledger.answered(*unanswered) {
                answers.views += *unanswered;
            }
            *unanswered = 0;
        };
        let mut route =
            |message: Vec<u8>, index: &mut usize, unanswered: &mut usize, answers: &mut Answers| {
                assert!(message.len() <= limit, "a message over the limit");
                if views.close_before == Some(*index) {
                    answers.close += ledger.close();
                }
                let requests = count(&message);
                if (views.shown)(*index) && ledger.expect(requests) {
                    if (views.arrives)(*index) {
                        *unanswered += requests;
                    } else {
                        answers.reader += ledger.withdraw(requests);
                    }
                } else {
                    answers.reader += requests;
                }
                if views.late.is_none() {
                    view_answers(unanswered, answers);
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
                route(message, &mut index, &mut unanswered, &mut answers);
            }
            at = end;
        }
        let rest = cut.finish();
        if !rest.is_empty() {
            route(rest, &mut index, &mut unanswered, &mut answers);
        }
        if views.late == Some(true) {
            view_answers(&mut unanswered, &mut answers);
        }
        answers.close += ledger.close();
        view_answers(&mut unanswered, &mut answers);
        (answers, routed)
    }

    #[test]
    fn requests_are_counted_whole_and_only_whole() {
        assert_eq!(count(&stream()), 4);
        assert_eq!(count(b"\x1b[6"), 0);
        assert_eq!(count(b"\x1b[?6n\x1b[16n\x1b[60n"), 0);
        assert_eq!(count(&REQUEST.repeat(3)), 3);
    }

    #[test]
    fn a_request_answered_with_no_screen_gets_the_home_position_once() {
        assert_eq!(report_for(1).as_deref(), Some(HOME_REPORT));
        assert_eq!(report_for(2), Some(HOME_REPORT.repeat(2)));
        assert_eq!(report_for(0), None);
    }

    #[test]
    fn a_views_reports_are_counted_whole_and_only_whole() {
        assert_eq!(reports(b"\x1b[12;40R"), 1);
        assert_eq!(reports(b"\x1b[1;1R\x1b[3;4Rls\r"), 2);
        assert_eq!(reports(b"x\x1b[\x1b[2;3R"), 1);
        assert_eq!(reports(HOME_REPORT), 1);
        for not_one in [
            &b"\x1b[;1R"[..],
            b"\x1b[1R",
            b"\x1b[1;R",
            b"\x1b[1;2",
            b"\x1b[6n",
            b"[1;1R",
        ] {
            assert_eq!(reports(not_one), 0, "{not_one:?}");
        }
    }

    /// The three ways a request can be answered, in every order against the
    /// close: exactly one of them answers.
    #[test]
    fn the_view_the_close_and_the_reader_answer_each_request_once() {
        // The view answers before the close: the close has nothing to answer.
        let ledger = ViewAnswers::default();
        assert!(ledger.expect(1));
        assert!(ledger.answered(1));
        assert_eq!(ledger.close(), 0);

        // The close comes first: it answers, and the view's late answer is refused.
        let ledger = ViewAnswers::default();
        assert!(ledger.expect(2));
        assert_eq!(ledger.close(), 2);
        assert!(!ledger.answered(1));
        assert_eq!(ledger.close(), 0, "a second close answers nothing more");

        // A request that reaches the session after its close is the reader's.
        assert!(!ledger.expect(1));

        // A message that never reached its view goes back to the reader, unless
        // the close already took it.
        let ledger = ViewAnswers::default();
        assert!(ledger.expect(1));
        assert_eq!(ledger.withdraw(1), 1);
        assert_eq!(ledger.close(), 0);
        let ledger = ViewAnswers::default();
        assert!(ledger.expect(1));
        assert_eq!(ledger.close(), 1);
        assert_eq!(ledger.withdraw(1), 0);

        // A report nobody asked for (a key that encodes the same way) is not
        // counted below zero, and input with no report is not the ledger's.
        let ledger = ViewAnswers::default();
        assert!(ledger.answered(3));
        assert!(ledger.expect(1));
        assert_eq!(ledger.close(), 1);
        assert!(ledger.answered(0));
    }

    /// Every way of splitting the output into reads, every pattern of a view
    /// being there, taking the message or not, and every point the close can
    /// come at, with the view answering at once or late: each request is
    /// answered exactly once (by a view, the close or the reader), no byte is
    /// lost or reordered, and no message is over the limit.
    #[test]
    fn split_reads_views_and_a_close_answer_every_request_exactly_once() {
        let stream = stream();
        let requests = count(&stream);
        let shown: [&dyn Fn(usize) -> bool; 4] =
            [&|_| false, &|_| true, &|index| index % 2 == 0, &|index| {
                index % 3 == 1
            }];
        let arrives: [&dyn Fn(usize) -> bool; 2] = [&|_| true, &|index| index % 4 != 3];
        for first in 1..=stream.len() {
            for second in [1, 3, 64] {
                for limit in [REQUEST.len(), 7, 64] {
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
                                    let (answers, routed) =
                                        run(&stream, &[first, second], limit, views);
                                    let case = format!(
                                        "reads {first},{second} limit {limit} close {close_before:?} late {late:?}: {answers:?}"
                                    );
                                    assert_eq!(routed, stream, "{case}");
                                    assert_eq!(
                                        answers.views + answers.reader + answers.close,
                                        requests,
                                        "{case}"
                                    );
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
    fn a_replay_drops_requests_and_keeps_everything_else() {
        let stream = stream();
        let replayed = without_requests(&stream);
        assert_eq!(count(&replayed), 0);
        let mut expected = Vec::new();
        expected.extend_from_slice(b"prompt \x1b[1mbold\x1b[0m ");
        expected.extend_from_slice(b" \x1b[6 not one \x1b[ \x1b[60n \x1b[?6n tail ");
        assert_eq!(replayed.as_ref(), expected.as_slice());
        assert!(matches!(without_requests(b"plain"), Cow::Borrowed(_)));
    }
}
