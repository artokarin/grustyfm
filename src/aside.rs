// SPDX-License-Identifier: GPL-3.0-or-later

//! Calls that can be let go: a server or a disk that has stopped answering holds a thread
//! nobody waits for, and not the operation.
//!
//! A `Cancellable` does not reach far enough. Of gvfs's calls it ends only those made over
//! D-Bus — a query, a deletion, a rename. Cancelled in the middle of a read, a write or a
//! close, the client sends the server a request to cancel and then waits for the answer to
//! *that* with no `Cancellable` at all (`gdaemonfileinputstream.c`, `io_allow_cancel =
//! !op->sent_cancel`), and `g_file_enumerator_next_file` never looks at the one it is given.
//! Measured on a `gvfsd` stopped with a signal: the read, the write and the close were still
//! waiting two seconds after the cancellation, and ended only once it went on. And a system
//! call on a folder the system mounted — NFS, sshfs, rclone — is cancelled by nothing. "Cancel"
//! did not stop such a copy: it kept its disks from the other operations, the machine awake
//! and the window open.
//!
//! So a call to a place that is far away ([`crate::gfile::is_far`]) is made by a helper of the
//! thread it is made from, which waits for the answer or for the cancellation. One helper for
//! a thread, not one for a call: gvfs keeps a connection of its own for each thread, and would
//! open one every time.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gio::prelude::*;

/// How often a call being waited for looks whether it has been cancelled.
const LOOK: Duration = Duration::from_millis(20);

/// How long a cancelled call is given to end by itself: most do at once, and leave nothing
/// behind then.
const GRACE: Duration = Duration::from_millis(100);

type Job = Box<dyn FnOnce() + Send>;

thread_local! {
    /// This thread's helper, once it has needed one. It ends with the thread, or once it is
    /// let go and its call has ended after all.
    static HELPER: RefCell<Option<Sender<Job>>> = const { RefCell::new(None) };
    /// This thread is a helper: what it calls it calls itself.
    static HELPS: Cell<bool> = const { Cell::new(false) };
}

/// What has come of a call.
enum Answer<T> {
    Awaited,
    Here(std::thread::Result<T>),
    /// Nobody waits for it any more.
    LetGo,
}

struct Slot<T> {
    answer: Mutex<Answer<T>>,
    came: Condvar,
}

impl<T> Slot<T> {
    fn lock(&self) -> MutexGuard<'_, Answer<T>> {
        self.answer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Makes a call that may wait without end, and waits for it until `until` is cancelled:
/// `None` if it had not ended by then. `work` is to be one call, or a loop that asks `until`
/// itself: whatever it does after the call it was let go in, it does unseen.
pub fn call<T: Send + 'static>(
    until: &gio::Cancellable,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    call_or(until, work, drop)
}

/// [`call`], an answer that comes when it is no longer waited for given to `unwanted`, on the
/// helper: a stream has to be closed there, and not wherever it is dropped.
pub fn call_or<T: Send + 'static>(
    until: &gio::Cancellable,
    work: impl FnOnce() -> T + Send + 'static,
    unwanted: impl FnOnce(T) + Send + 'static,
) -> Option<T> {
    if HELPS.get() {
        return Some(work());
    }
    let slot = Arc::new(Slot { answer: Mutex::new(Answer::Awaited), came: Condvar::new() });
    let filled = slot.clone();
    hand_over(Box::new(move || {
        let answer = catch_unwind(AssertUnwindSafe(work));
        let mut place = filled.lock();
        if matches!(*place, Answer::LetGo) {
            drop(place);
            if let Ok(answer) = answer {
                unwanted(answer);
            }
            return;
        }
        *place = Answer::Here(answer);
        filled.came.notify_one();
    }));

    let mut cancelled_at = None;
    let mut place = slot.lock();
    loop {
        if matches!(*place, Answer::Here(_)) {
            let Answer::Here(answer) = std::mem::replace(&mut *place, Answer::LetGo) else {
                unreachable!("just looked at");
            };
            return Some(answer.unwrap_or_else(|panic| resume_unwind(panic)));
        }
        if until.is_cancelled() && cancelled_at.get_or_insert_with(Instant::now).elapsed() >= GRACE
        {
            *place = Answer::LetGo;
            drop(place);
            HELPER.take();
            tracing::warn!("A call was let go: what it was made to has stopped answering");
            return None;
        }
        place = slot.came.wait_timeout(place, LOOK).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// Gives `job` to this thread's helper, starting one if there is none. With no thread to be
/// had, the job is done here.
fn hand_over(job: Job) {
    let job = HELPER.with_borrow_mut(|helper| match helper {
        Some(sender) => sender.send(job).err().map(|refused| refused.0),
        None => Some(job),
    });
    let Some(job) = job else { return };
    let (sender, jobs) = channel::<Job>();
    let started = std::thread::Builder::new().name("aside".to_owned()).spawn(move || {
        HELPS.set(true);
        for job in jobs {
            job();
        }
    });
    match started {
        Ok(_) => {
            // The thread has just started: it takes what it is sent.
            if let Err(refused) = sender.send(job) {
                (refused.0)();
            }
            HELPER.set(Some(sender));
        }
        Err(error) => {
            tracing::warn!(%error, "No thread to make a call on; it is waited for");
            job();
        }
    }
}

/// The `Cancellable` of the last question of several, each of which makes the one before it of
/// no use: what is typed into a field is judged anew with every letter. Asking the next cancels
/// the last, and so does dropping this, as the dialog goes.
#[derive(Default)]
pub struct Latest(RefCell<Option<gio::Cancellable>>);

impl Latest {
    pub fn ask(&self) -> gio::Cancellable {
        let next = gio::Cancellable::new();
        if let Some(last) = self.0.replace(Some(next.clone())) {
            last.cancel();
        }
        next
    }

    /// Nothing is asked any more: the last question is of no use either.
    pub fn no_more(&self) {
        if let Some(last) = self.0.take() {
            last.cancel();
        }
    }
}

impl Drop for Latest {
    fn drop(&mut self) {
        self.no_more();
    }
}

/// How long what is left to clear away waits for a place that says nothing, once the operation
/// is cancelled.
const PATIENCE: Duration = Duration::from_secs(10);

/// Until when a cancelled operation goes on clearing up after itself: deleting what it had not
/// finished, putting back what it had moved aside.
///
/// That has to go on after the cancellation, and so cannot go by the operation's own
/// `Cancellable`. It went by none, and a server that had stopped answering kept the operation
/// for ever. Now it goes on for as long as it gets answers, however many it needs, and gives
/// up when none has come for [`PATIENCE`]. **Nothing more is touched after that**, the server
/// answering again or not: an hour later the file of that name may be another copy, made anew.
#[derive(Clone, Debug)]
pub struct Patience {
    over: gio::Cancellable,
    heard: Arc<Mutex<Instant>>,
    limit: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self::of(PATIENCE)
    }
}

impl Patience {
    pub fn of(limit: Duration) -> Self {
        Self { over: gio::Cancellable::new(), heard: Arc::new(Mutex::new(Instant::now())), limit }
    }

    /// Cancelled when the patience has run out. Never, until [`Self::begin`].
    pub fn over(&self) -> &gio::Cancellable {
        &self.over
    }

    /// The operation is cancelled: from now on every silence is counted.
    pub fn begin(&self) {
        self.heard();
        let patience = self.clone();
        let watching = move || {
            loop {
                let silence = patience.last_heard().elapsed();
                match patience.limit.checked_sub(silence).filter(|left| !left.is_zero()) {
                    Some(left) => std::thread::sleep(left),
                    None => break,
                }
            }
            patience.over.cancel();
        };
        if let Err(error) = std::thread::Builder::new().name("patience".to_owned()).spawn(watching)
        {
            tracing::warn!(%error, "No thread to count the patience on; there is none");
            self.over.cancel();
        }
    }

    /// An answer has come: the silence is counted from now.
    pub fn heard(&self) {
        *self.heard.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// One that has run out already.
    #[cfg(test)]
    pub fn lost() -> Self {
        let patience = Self::default();
        patience.over.cancel();
        patience
    }

    fn last_heard(&self) -> Instant {
        *self.heard.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::thread::ThreadId;

    /// Cancelled in `millis`.
    fn cancelled_in(millis: u64) -> gio::Cancellable {
        let cancellable = gio::Cancellable::new();
        let later = cancellable.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(millis));
            later.cancel();
        });
        cancellable
    }

    #[test]
    fn a_call_that_answers_is_answered() {
        let never = gio::Cancellable::new();
        assert_eq!(call(&never, || 7), Some(7));
    }

    /// One helper for a thread: gvfs has a connection for each thread that calls it.
    #[test]
    fn the_calls_of_one_thread_are_made_by_one_helper() {
        let never = gio::Cancellable::new();
        let who = |until: &gio::Cancellable| call(until, || std::thread::current().id()).unwrap();
        let helper: ThreadId = who(&never);
        assert_ne!(helper, std::thread::current().id());
        assert_eq!(who(&never), helper);
        // And what a helper calls it calls itself.
        let inner = gio::Cancellable::new();
        assert_eq!(call(&never, move || who(&inner)), Some(helper));
    }

    /// A call that does not end is let go once it is cancelled, and the next one is made by
    /// another helper.
    #[test]
    fn a_call_that_does_not_end_is_let_go() {
        let (go_on, stuck) = mpsc::channel::<()>();
        let (unwanted, given) = mpsc::channel();
        let began = Instant::now();
        let answer = call_or(
            &cancelled_in(50),
            move || {
                let _ = stuck.recv();
                "late"
            },
            move |answer| unwanted.send(answer).unwrap(),
        );
        assert_eq!(answer, None);
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());

        assert_eq!(call(&gio::Cancellable::new(), || 7), Some(7));

        // It answers after all, and what it answers is dealt with where it came.
        go_on.send(()).unwrap();
        assert_eq!(given.recv_timeout(Duration::from_secs(10)), Ok("late"));
    }

    /// One that ends by itself a moment after the cancellation is not left behind.
    #[test]
    fn a_cancelled_call_has_a_moment_to_end_by_itself() {
        let until = cancelled_in(30);
        let asked = until.clone();
        let answer = call(&until, move || {
            while !asked.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            "ended"
        });
        assert_eq!(answer, Some("ended"));
    }

    #[test]
    fn a_panic_is_the_callers() {
        let caught = catch_unwind(|| {
            call(&gio::Cancellable::new(), || resume_unwind(Box::new("a deliberate panic")))
        });
        assert!(caught.is_err());
        assert_eq!(call(&gio::Cancellable::new(), || 7), Some(7));
    }

    #[test]
    fn of_several_questions_only_the_last_is_waited_for() {
        let questions = Latest::default();
        let (first, second) = (questions.ask(), questions.ask());
        assert_eq!((first.is_cancelled(), second.is_cancelled()), (true, false));
        drop(questions);
        assert!(second.is_cancelled());
    }

    #[test]
    fn patience_runs_out_in_silence_and_not_before() {
        let patience = Patience::of(Duration::from_millis(200));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!patience.over().is_cancelled(), "it is counted from the cancellation");

        patience.begin();
        // Answers every now and then, for much longer than the patience is.
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(30));
            patience.heard();
        }
        assert!(!patience.over().is_cancelled(), "it ran out though the answers were coming");

        let ran_out = Arc::new(AtomicBool::new(false));
        let noted = ran_out.clone();
        patience.over().connect_cancelled(move |_| noted.store(true, Ordering::SeqCst));
        std::thread::sleep(Duration::from_millis(600));
        assert!(ran_out.load(Ordering::SeqCst), "it did not run out");
    }
}
