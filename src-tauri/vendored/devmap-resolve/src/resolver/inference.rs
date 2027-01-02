//! The bound on type inference that asks itself another question.
//!
//! What a receiver's type is can depend on another value's type, and that on a
//! third: `let x = x.clone()` asks what `x` is, `const a = b.make()` asks what
//! `b` is. The functions that answer call each other through some fifty others,
//! and each walk that carries a depth restarts it at zero when it crosses into
//! the next one. So no depth of theirs bounds the whole, and a repository that
//! writes `x = x.f()` recursed until the stack ended and took the build with it.
//!
//! Every such loop passes through one of two questions:
//! [`Resolver::receiver_type_for`](super::Resolver::receiver_type_for) and, for
//! Go's own evaluator, the type of a package-level variable. Each opens an
//! [`InferenceFrame`] for as long as it is being answered:
//!
//! * a question that is already open is a cycle, and its type is not known;
//! * [`MAX_INFERENCE_DEPTH`] bounds a chain that never repeats, such as five
//!   hundred locals each made from the one before;
//! * [`MAX_INFERENCE_STEPS`] bounds the work of one outermost question. Without
//!   it a cut cycle would send every fallback branch round the cycle again,
//!   and the crash would become a hang.
//!
//! All three answer "not known", which the unresolved ledger already counts as
//! an uninferred receiver. A question is a pure function of the index and its
//! arguments, so one that re-entered itself could only ever have overflowed:
//! refusing it changes no answer that used to be given.
//!
//! The frames belong to the call stack, so they are thread-local. On the
//! resolver they would be shared by rayon's workers, and one file's answer
//! would depend on what another thread was asking. Nothing below a frame may
//! cache an answer, since an answer may be the cut one.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Most questions one answer may have open at once. Over 68 public repositories
/// (2026-12-24) the deepest chain that was not a cycle opened 13.
pub(super) const MAX_INFERENCE_DEPTH: usize = 32;

/// The same bound for Go's package variables. The deepest chain there opened 3
/// or fewer, and each question holds a whole expression evaluation on the
/// stack, so a chain costs several times what a receiver's does.
pub(super) const MAX_GO_VARIABLE_DEPTH: usize = 8;

/// Most questions one outermost answer may ask in all. The same repositories
/// never asked more than 197. Every receiver of a hostile file can spend the
/// whole of this, so it is what such a file costs per call.
pub(super) const MAX_INFERENCE_STEPS: usize = 512;

#[derive(Default)]
struct OpenQuestions {
    /// Hashes, not the questions: this is asked for every receiver, and the
    /// strings would be cloned each time.
    frames: Vec<u64>,
    steps: usize,
}

thread_local! {
    static OPEN: RefCell<OpenQuestions> = RefCell::new(OpenQuestions::default());
}

/// One question being answered; dropping it closes the question.
#[must_use = "the question is open only while the frame lives"]
pub(super) struct InferenceFrame(());

impl InferenceFrame {
    /// Open `question`, or `None` when it is already open on this call stack
    /// or a bound is spent. `question` must name everything the answer depends
    /// on besides the index.
    pub(super) fn open(question: impl Hash) -> Option<Self> {
        Self::open_within(MAX_INFERENCE_DEPTH, question)
    }

    /// [`Self::open`] with at most `max_depth` questions open.
    pub(super) fn open_within(max_depth: usize, question: impl Hash) -> Option<Self> {
        let mut hasher = DefaultHasher::new();
        question.hash(&mut hasher);
        let key = hasher.finish();
        OPEN.with_borrow_mut(|open| {
            if open.frames.is_empty() {
                open.steps = 0;
            }
            if open.steps >= MAX_INFERENCE_STEPS
                || open.frames.len() >= max_depth
                || open.frames.contains(&key)
            {
                return None;
            }
            open.steps += 1;
            open.frames.push(key);
            Some(Self(()))
        })
    }
}

impl Drop for InferenceFrame {
    fn drop(&mut self) {
        OPEN.with_borrow_mut(|open| {
            open.frames.pop();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_question_is_refused_and_a_closed_one_is_not() {
        let first = InferenceFrame::open("x").expect("nothing is open");
        assert!(InferenceFrame::open("x").is_none());
        let other = InferenceFrame::open("y").expect("another question");
        drop(other);
        drop(first);
        assert!(InferenceFrame::open("x").is_some());
    }

    #[test]
    fn depth_is_bounded_and_recovers() {
        let frames: Vec<_> = (0..MAX_INFERENCE_DEPTH)
            .map(|i| InferenceFrame::open(i).expect("within the bound"))
            .collect();
        assert!(InferenceFrame::open("one more").is_none());
        drop(frames);
        assert!(InferenceFrame::open("one more").is_some());
    }

    #[test]
    fn steps_are_bounded_per_outermost_question() {
        let outer = InferenceFrame::open("outer").expect("open");
        let answered = (0..2 * MAX_INFERENCE_STEPS)
            .filter(|i| InferenceFrame::open(i).is_some())
            .count();
        assert_eq!(answered, MAX_INFERENCE_STEPS - 1);
        drop(outer);
        assert!(InferenceFrame::open("next").is_some());
    }

    #[test]
    fn a_panic_closes_the_questions_it_unwinds_through() {
        let unwound = std::panic::catch_unwind(|| {
            let _frame = InferenceFrame::open("x").expect("open");
            panic!("while answering");
        });
        assert!(unwound.is_err());
        assert!(InferenceFrame::open("x").is_some());
    }
}
