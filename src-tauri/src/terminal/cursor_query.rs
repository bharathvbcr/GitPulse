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

use std::borrow::Cow;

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

/// What the reader writes back for `message`: one home report per request,
/// unless a view that answers was shown the message, which then answers
/// instead. `None` when there is nothing to write.
pub(super) fn reply(message: &[u8], shown_to_an_answering_view: bool) -> Option<Vec<u8>> {
    let requests = count(message);
    (requests > 0 && !shown_to_an_answering_view).then(|| HOME_REPORT.repeat(requests))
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

    /// Feeds `stream` through a cut in reads of `sizes` (cycled), each read's
    /// messages routed to a view when `shown(message_index)` says so, and
    /// returns (requests a view was shown, the reader's replies, every byte
    /// routed in order).
    fn run(
        stream: &[u8],
        sizes: &[usize],
        limit: usize,
        shown: impl Fn(usize) -> bool,
    ) -> (usize, Vec<u8>, Vec<u8>) {
        let mut cut = RequestCut::default();
        let (mut to_views, mut replies, mut routed) = (0, Vec::new(), Vec::new());
        let mut index = 0;
        let mut route = |message: Vec<u8>, index: &mut usize| {
            assert!(message.len() <= limit, "a message over the limit");
            let view = shown(*index);
            *index += 1;
            if view {
                to_views += count(&message);
            }
            if let Some(reply) = reply(&message, view) {
                replies.extend_from_slice(&reply);
            }
            routed.extend_from_slice(&message);
        };
        let mut at = 0;
        for size in sizes.iter().cycle() {
            if at >= stream.len() {
                break;
            }
            let end = (at + size).min(stream.len());
            for message in cut.messages(&stream[at..end], limit) {
                route(message, &mut index);
            }
            at = end;
        }
        let rest = cut.finish();
        if !rest.is_empty() {
            route(rest, &mut index);
        }
        (to_views, replies, routed)
    }

    #[test]
    fn requests_are_counted_whole_and_only_whole() {
        assert_eq!(count(&stream()), 4);
        assert_eq!(count(b"\x1b[6"), 0);
        assert_eq!(count(b"\x1b[?6n\x1b[16n\x1b[60n"), 0);
        assert_eq!(count(&REQUEST.repeat(3)), 3);
    }

    #[test]
    fn a_request_no_view_was_shown_is_answered_once_by_the_reader() {
        assert_eq!(reply(REQUEST, false).as_deref(), Some(HOME_REPORT));
        assert_eq!(
            reply(&REQUEST.repeat(2), false),
            Some(HOME_REPORT.repeat(2))
        );
        assert_eq!(reply(REQUEST, true), None, "the view answers it");
        assert_eq!(reply(b"no request \x1b[6", false), None);
    }

    /// Every way of splitting the output into reads, and every pattern of a
    /// view being there or not per message, ends with each request answered
    /// exactly once (by a view or by the reader), no byte lost or reordered,
    /// and no message over the limit.
    #[test]
    fn split_reads_and_a_view_coming_and_going_answer_every_request_exactly_once() {
        let stream = stream();
        let requests = count(&stream);
        let shown_patterns: [&dyn Fn(usize) -> bool; 4] =
            [&|_| false, &|_| true, &|index| index % 2 == 0, &|index| {
                index % 3 == 1
            }];
        for first in 1..=stream.len() {
            for second in [1, 2, 3, 5, 64] {
                for limit in [REQUEST.len(), 5, 7, 64] {
                    for shown in shown_patterns {
                        let (to_views, replies, routed) =
                            run(&stream, &[first, second], limit, shown);
                        assert_eq!(routed, stream, "reads {first},{second} limit {limit}");
                        assert_eq!(
                            to_views + replies.len() / HOME_REPORT.len(),
                            requests,
                            "reads {first},{second} limit {limit}: {to_views} to views, replies {:?}",
                            String::from_utf8_lossy(&replies)
                        );
                        assert_eq!(
                            replies,
                            HOME_REPORT.repeat(replies.len() / HOME_REPORT.len())
                        );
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
