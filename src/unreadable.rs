// SPDX-License-Identifier: GPL-3.0-or-later

//! What a copy or a move cannot read, and the question whether to go on without it.
//!
//! One file nobody may read used to stop a copy of ten thousand at the hundredth. Now the
//! operation's thread asks and waits, as it waits while it is paused, and what the user has it
//! skip is listed at the end, each with its reason: a copy with something left out must not pass
//! for a whole one.
//!
//! **Only about reading the source.** What cannot be written — the disk is full, or gone — would
//! not be written for the next file either, and stops the operation as it always did.
//!
//! **A folder is replaced whole or not at all.** Something skipped in a folder that was to replace
//! another leaves the other in its place: with the new one in part and the old one deleted, what
//! was only in the skipped file would be nowhere. The question says so.
//!
//! This is the thread's side; the question itself is `crate::app`'s (`skip_question.rs`).

use std::path::PathBuf;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Something a copy could not read, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub source: PathBuf,
    /// Its path within what was marked, by the names the user knows.
    pub name: String,
    /// It is a folder: nothing of what is in it is known.
    pub folder: bool,
    pub reason: String,
}

/// What the user is asked: whether to go on without `what`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub what: Unread,
    /// The folder it is in that was to replace another, by name: without `what` it does not.
    pub replacing: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// On without this one.
    Skip,
    /// And without whatever else cannot be read, with no more questions.
    SkipAll,
}

/// What came of asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    GoOn,
    /// The operation was cancelled, which is how "Stop" is answered too.
    Stopped,
    /// There is nobody to answer.
    Nobody,
}

/// How long the thread sleeps before it looks at the cancellation flag again, as while paused.
const POLL: Duration = Duration::from_millis(100);

/// Where the operation's thread leaves a question, and waits for the answer.
#[derive(Default)]
pub struct Questions {
    state: Mutex<State>,
    answered: Condvar,
}

#[derive(Default)]
struct State {
    /// Somebody looks here for questions.
    heard: bool,
    skip_all: bool,
    /// How many have been asked: the number of the one that waits.
    asked: u64,
    waiting: Option<Question>,
    answer: Option<Answer>,
}

impl Questions {
    /// From now on there is somebody to answer. Without that nobody is waited for: the engine
    /// is driven from tests too.
    pub fn listen(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.heard = true;
        }
    }

    /// Asks, and waits until there is an answer or `stopped` says that there will be none.
    /// Blocking: on the operation's thread.
    pub fn ask(&self, question: Question, stopped: impl Fn() -> bool) -> Asked {
        let Ok(mut state) = self.state.lock() else { return Asked::Nobody };
        if stopped() {
            return Asked::Stopped;
        }
        if !state.heard {
            return Asked::Nobody;
        }
        if state.skip_all {
            return Asked::GoOn;
        }
        state.asked += 1;
        state.waiting = Some(question);
        state.answer = None;
        loop {
            if stopped() {
                state.waiting = None;
                return Asked::Stopped;
            }
            if let Some(answer) = state.answer.take() {
                state.waiting = None;
                state.skip_all = answer == Answer::SkipAll;
                return Asked::GoOn;
            }
            state = match self.answered.wait_timeout(state, POLL) {
                Ok((state, _)) => state,
                Err(_) => return Asked::Nobody,
            };
        }
    }

    /// The question that waits for an answer, with its number.
    pub fn waiting(&self) -> Option<(u64, Question)> {
        let state = self.state.lock().ok()?;
        state.waiting.clone().filter(|_| state.answer.is_none()).map(|asked| (state.asked, asked))
    }

    /// Whether one does.
    pub fn is_waiting(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.waiting.is_some() && state.answer.is_none())
    }

    /// Answers question `number`, if that is the one that waits.
    pub fn answer(&self, number: u64, answer: Answer) {
        if let Ok(mut state) = self.state.lock()
            && state.asked == number
            && state.waiting.is_some()
        {
            state.answer = Some(answer);
            self.answered.notify_all();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::progress_dialog::MultiFileProgressReporter;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Runs `work`, whose questions are answered by `answer` as they come — `None` stops the
    /// operation — and hands back what was asked too.
    pub(crate) fn answering<T: Send>(
        reporter: &MultiFileProgressReporter,
        answer: impl Fn(&Question) -> Option<Answer> + Sync,
        work: impl FnOnce() -> T + Send,
    ) -> (Vec<Question>, T) {
        reporter.questions.listen();
        let over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let user = scope.spawn(|| {
                let mut asked = Vec::new();
                while !over.load(Ordering::Relaxed) {
                    if let Some((number, question)) = reporter.questions.waiting() {
                        match answer(&question) {
                            Some(answer) => reporter.questions.answer(number, answer),
                            None => reporter.cancel(),
                        }
                        if asked.last() != Some(&question) {
                            asked.push(question);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                asked
            });
            let done = scope.spawn(work).join();
            over.store(true, Ordering::Relaxed);
            let asked = user.join().unwrap();
            (asked, done.unwrap())
        })
    }

    fn about(name: &str) -> Question {
        let what =
            Unread { source: name.into(), name: name.into(), folder: false, reason: "no".into() };
        Question { what, replacing: None }
    }

    #[test]
    fn each_is_asked_about_until_all_are_to_be_skipped() {
        let reporter = MultiFileProgressReporter::new();
        let answer = |question: &Question| {
            Some(if question.what.name == "b" { Answer::SkipAll } else { Answer::Skip })
        };
        let (asked, went) = answering(&reporter, answer, || {
            ["a", "b", "c", "d"].map(|name| reporter.questions.ask(about(name), || false))
        });
        assert_eq!(went, [Asked::GoOn; 4]);
        assert_eq!(asked, [about("a"), about("b")]);
        assert!(!reporter.questions.is_waiting());
    }

    #[test]
    fn a_cancellation_ends_the_waiting() {
        let reporter = MultiFileProgressReporter::new();
        let stopped = || reporter.is_cancelled();
        let (asked, went) =
            answering(&reporter, |_| None, || reporter.questions.ask(about("a"), stopped));
        assert_eq!((asked.len(), went), (1, Asked::Stopped));
        assert!(!reporter.questions.is_waiting());
        // Nor is anything asked after it.
        assert_eq!(reporter.questions.ask(about("b"), stopped), Asked::Stopped);
    }

    #[test]
    fn with_nobody_to_answer_nothing_waits() {
        assert_eq!(Questions::default().ask(about("a"), || false), Asked::Nobody);
    }

    /// A question left on the screen after its operation has gone on must answer no other.
    #[test]
    fn an_answer_is_to_the_question_it_was_given_to() {
        let questions = Questions::default();
        questions.listen();
        std::thread::scope(|scope| {
            let asked = scope.spawn(|| questions.ask(about("a"), || false));
            while !questions.is_waiting() {
                std::thread::yield_now();
            }
            let (number, _) = questions.waiting().unwrap();
            questions.answer(number + 1, Answer::SkipAll);
            questions.answer(number - 1, Answer::SkipAll);
            assert!(questions.is_waiting());
            questions.answer(number, Answer::Skip);
            assert_eq!(asked.join().unwrap(), Asked::GoOn);
        });
    }
}
