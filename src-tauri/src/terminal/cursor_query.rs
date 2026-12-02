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
//! the requests it holds ([`without_requests`]): each was answered when it was
//! printed.
//!
//! A closing session refuses its view's input, answers included, and conhost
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
/// waiting, and any output after them says they were answered.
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

/// `bytes` with no request left in it, for a replay to a view taking a
/// session over: whoever was shown each request when it was printed, or the
/// reader, has answered it, and a second answer would reach the program as
/// typed input. Each request becomes `ESC [ 0 n`, which no terminal answers
/// (xterm.js's `deviceStatus` answers 5 and 6 only), rather than being cut
/// out: cutting would join what was around it, and `ESC [` + a request +
/// `6 n` would become a request again. The bytes keep their length and every
/// escape still ends where it did, so the view parses the rest as before.
pub(super) fn without_requests(bytes: &[u8]) -> Cow<'_, [u8]> {
    if count(bytes) == 0 {
        return Cow::Borrowed(bytes);
    }
    let mut out = bytes.to_vec();
    let mut at = 0;
    while let Some(found) = out[at..]
        .windows(REQUEST.len())
        .position(|window| window == REQUEST)
    {
        out[at + found + 2] = b'0';
        at += found + REQUEST.len();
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

    /// The reviewer's case: a key that encodes like a report (xterm's
    /// Shift+F3 is `ESC [ 1 ; 2 R`) typed while a request waits does not stop
    /// the close answering it. Nothing typed reaches the ledger at all: only
    /// the program's output does.
    #[test]
    fn a_key_that_looks_like_a_report_does_not_cancel_the_close_answer() {
        let wait = ConsoleWait::default();
        assert!(wait.expect(REQUEST));
        // Typed input (Shift+F3, Ctrl+F3) has no way in: the ledger reads output.
        assert_eq!(wait.close(), 1);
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
                                            } else if request.view == 1 && request.close == 1 {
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
        let replayed = without_requests(&stream);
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
        assert_eq!(replayed.as_ref(), expected.as_slice());
        assert!(matches!(without_requests(b"plain"), Cow::Borrowed(_)));
    }

    /// The reviewer's case: cutting a request out of `ESC [` + request + `6 n`
    /// joined the two halves into a new request, which a view taking the
    /// session over would answer.
    #[test]
    fn a_replay_never_joins_what_was_around_a_request_into_a_new_one() {
        for crafted in [
            [b"\x1b[".as_slice(), REQUEST, b"6n"].concat(),
            [b"\x1b[\x1b[".as_slice(), REQUEST, b"6n6n"].concat(),
            [b"\x1b".as_slice(), REQUEST, b"[6n"].concat(),
            [b"\x1b[6".as_slice(), REQUEST, b"n"].concat(),
        ] {
            let replayed = without_requests(&crafted);
            assert_eq!(count(&replayed), 0, "{crafted:?} became {replayed:?}");
            assert_eq!(replayed.len(), crafted.len());
        }
    }
}
