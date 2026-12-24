// SPDX-License-Identifier: GPL-3.0-or-later

//! What a folder of this machine's holds of a far away place — the mount point of a server, a
//! link to a file there — asked about so that a server which says nothing holds up nothing.
//!
//! A home folder with `~/work` mounted through sshfs is a near folder, and was read as one: a
//! `stat` of each entry, waited for. The server gone, that one never came back: the folder did
//! not open, each visit and each change in it took a thread of the shared pool for good, and at
//! the start, where the main thread reads it, there was no window at all.
//!
//! So the question is put here, and its answer waited for no longer than a moment
//! ([`Asked::wait`]). One that comes after that is not lost: it is handed on when it does
//! ([`Asked::later`]). **One thread asks each place, one question at a time**: a place that is
//! silent holds that one thread, however often the folder is read meanwhile, and what is asked of
//! it next does not wait the moment again. [`crate::aside`] is for a call an operation cannot go
//! on without: that is waited for until it is cancelled.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A question that has been put. Dropped, it is not wanted any more: not asked at all, if its
/// turn has not come, and its answer goes nowhere.
pub struct Asked<T> {
    slot: Arc<Slot<T>>,
    at: Instant,
    /// How long the place had been silent when it was put.
    behind: Duration,
}

enum State<T> {
    Awaited,
    Here(T),
    /// Not waited for any more: the answer goes to this.
    Later(Box<dyn FnOnce(T) + Send>),
    Over,
}

struct Slot<T> {
    state: Mutex<State<T>>,
    came: Condvar,
}

impl<T> Slot<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fill(&self, answer: T) {
        let mut state = self.lock();
        match std::mem::replace(&mut *state, State::Over) {
            State::Later(later) => {
                drop(state);
                later(answer);
            }
            _ => {
                *state = State::Here(answer);
                self.came.notify_one();
            }
        }
    }
}

struct Job {
    is_wanted: Box<dyn Fn() -> bool + Send>,
    run: Box<dyn FnOnce() + Send>,
}

/// A place with a thread that asks it.
#[derive(Default)]
struct Place {
    queue: VecDeque<Job>,
    /// When the question it is at was put to it.
    since: Option<Instant>,
}

/// The places being asked, by mount point. One is here for as long as its thread is.
static PLACES: Mutex<BTreeMap<PathBuf, Place>> = Mutex::new(BTreeMap::new());

fn places() -> MutexGuard<'static, BTreeMap<PathBuf, Place>> {
    PLACES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Puts a question to the far away place mounted at `point`: `work`, on that place's thread, once
/// what was asked of it before has been answered.
pub fn ask<T: Send + 'static>(point: &Path, work: impl FnOnce() -> T + Send + 'static) -> Asked<T> {
    let slot = Arc::new(Slot { state: Mutex::new(State::Awaited), came: Condvar::new() });
    let (asked, wanted) = (Arc::downgrade(&slot), Arc::downgrade(&slot));
    let job = Job {
        is_wanted: Box::new(move || wanted.strong_count() > 0),
        run: Box::new(move || {
            // A panic is told of by the hook, and must not take the place's thread with it.
            if let Ok(answer) = catch_unwind(AssertUnwindSafe(work))
                && let Some(slot) = asked.upgrade()
            {
                slot.fill(answer);
            }
        }),
    };
    let mut places = places();
    let (starts, behind) = match places.get_mut(point) {
        Some(place) => {
            // A folder that changes all the while under a silent place asks again every second.
            place.queue.retain(|job| (job.is_wanted)());
            place.queue.push_back(job);
            (false, place.since.map_or(Duration::ZERO, |since| since.elapsed()))
        }
        None => {
            places.insert(point.to_path_buf(), Place { queue: [job].into(), since: None });
            (true, Duration::ZERO)
        }
    };
    drop(places);
    if starts {
        start(point.to_path_buf());
    }
    Asked { slot, at: Instant::now(), behind }
}

fn start(point: PathBuf) {
    let here = point.clone();
    let name = "far place".to_owned();
    if let Err(error) = std::thread::Builder::new().name(name).spawn(move || serve(&here)) {
        tracing::warn!(%error, "No thread to ask a far away place on; it is not asked");
        places().remove(&point);
    }
}

/// Puts the questions `point` is asked to it one by one, until there are no more.
fn serve(point: &Path) {
    loop {
        let job = {
            let mut places = places();
            let Some(place) = places.get_mut(point) else { return };
            let Some(job) = place.queue.pop_front() else {
                places.remove(point);
                return;
            };
            place.since = Some(Instant::now());
            job
        };
        if (job.is_wanted)() {
            (job.run)();
        }
    }
}

impl<T> Asked<T> {
    /// The answer, waited for no longer than `limit` — less the time the place had already kept
    /// silent for when this was asked. What has not come by then goes to [`Self::later`].
    pub fn wait(&self, limit: Duration) -> Option<T> {
        let until = self.at + limit.saturating_sub(self.behind);
        let mut state = self.slot.lock();
        loop {
            if matches!(*state, State::Here(_)) {
                let State::Here(answer) = std::mem::replace(&mut *state, State::Over) else {
                    unreachable!("just looked at");
                };
                return Some(answer);
            }
            let left = until.checked_duration_since(Instant::now()).filter(|left| !left.is_zero());
            let came = &self.slot.came;
            state = came.wait_timeout(state, left?).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Has the answer given to `then` when it comes, for as long as this is kept: on the place's
    /// thread, or here and now if it has come already.
    pub fn later(&self, then: impl FnOnce(T) + Send + 'static) {
        let mut state = self.slot.lock();
        match std::mem::replace(&mut *state, State::Over) {
            State::Here(answer) => {
                drop(state);
                then(answer);
            }
            _ => *state = State::Later(Box::new(then)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};

    const LONG: Duration = Duration::from_secs(10);
    const MOMENT: Duration = Duration::from_millis(50);

    /// A question that is answered once the sender is used or dropped.
    fn silent(point: &Path) -> (Asked<u32>, Sender<()>, Receiver<()>) {
        let (answer, answered) = channel::<()>();
        let (begun, begins) = channel::<()>();
        let asked = ask(point, move || {
            let _ = begun.send(());
            let _ = answered.recv();
            1
        });
        (asked, answer, begins)
    }

    fn is_asked(point: &Path) -> bool {
        places().contains_key(point)
    }

    /// Waits until the place's thread has ended, which it does with nothing left to ask.
    fn wait_until_done(point: &Path) {
        let end = Instant::now() + LONG;
        while is_asked(point) {
            assert!(Instant::now() < end, "the thread of {} goes on", point.display());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn an_answer_that_comes_at_once_is_waited_for() {
        let point = Path::new("/in-turn/answers");
        assert_eq!(ask(point, || 7).wait(LONG), Some(7));
        wait_until_done(point);
    }

    /// Silent, it is waited for once, and what is asked of it next not at all; the answers that
    /// come after all are handed on, in turn.
    #[test]
    fn a_silent_place_is_waited_for_once_and_answers_later() {
        let point = Path::new("/in-turn/silent");
        let (first, answer, begins) = silent(point);
        begins.recv_timeout(LONG).unwrap();
        assert_eq!(first.wait(MOMENT), None);

        let second = ask(point, || 2);
        let began = Instant::now();
        assert_eq!(second.wait(MOMENT), None);
        assert!(began.elapsed() < MOMENT, "waited for again: {:?}", began.elapsed());

        let (sender, late) = channel();
        for asked in [&first, &second] {
            let sender = sender.clone();
            asked.later(move |answer| sender.send(answer).unwrap());
        }
        answer.send(()).unwrap();
        let next = || late.recv_timeout(LONG).unwrap();
        assert_eq!((next(), next()), (1, 2));
        wait_until_done(point);
    }

    /// One silent place holds up no other.
    #[test]
    fn another_place_is_asked_meanwhile() {
        let (silent_one, _answer, begins) = silent(Path::new("/in-turn/one"));
        begins.recv_timeout(LONG).unwrap();
        assert_eq!(ask(Path::new("/in-turn/other"), || 3).wait(LONG), Some(3));
        assert_eq!(silent_one.wait(Duration::ZERO), None);
    }

    /// What nobody waits for any more is not asked: it does not pile up behind a silent place.
    #[test]
    fn a_question_dropped_is_not_put() {
        let point = Path::new("/in-turn/dropped");
        let (_first, answer, begins) = silent(point);
        begins.recv_timeout(LONG).unwrap();
        let (sender, put) = channel();
        for n in 0..100 {
            let sender = sender.clone();
            drop(ask(point, move || sender.send(n).unwrap()));
        }
        let last = ask(point, || 5);
        assert_eq!(places()[point].queue.len(), 1);
        answer.send(()).unwrap();
        assert_eq!(last.wait(LONG), Some(5));
        assert!(put.try_recv().is_err());
        wait_until_done(point);
    }

    /// An answer that came between the waiting and `later` is not lost.
    #[test]
    fn an_answer_there_already_is_handed_on_at_once() {
        let point = Path::new("/in-turn/meanwhile");
        let asked = ask(point, || 4);
        wait_until_done(point);
        let (sender, late) = channel();
        asked.later(move |answer| sender.send(answer).unwrap());
        assert_eq!(late.try_recv(), Ok(4));
    }

    #[test]
    fn a_panic_leaves_the_place_asked() {
        let point = Path::new("/in-turn/panic");
        let broken = ask(point, || std::panic::resume_unwind(Box::new("a deliberate panic")));
        let next = ask(point, || 6);
        assert_eq!(next.wait(LONG), Some(6));
        assert_eq!(broken.wait(Duration::ZERO), None::<()>);
        wait_until_done(point);
    }
}
