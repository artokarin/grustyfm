// SPDX-License-Identifier: GPL-3.0-or-later

//! The shared pool, and threads of their own for what may take without bound.
//!
//! The pool is sized to the processors, and a folder's listing waits for a thread of it:
//! one task that waits for as long as it likes — a walk of a tree, a server's round trips —
//! holds a thread a listing needs, and a few of them leave none. Those go to [`spawn_own`], and
//! so does the listing of a folder on a server ([`spawn_for`]).
//!
//! It is GLib's `GThreadPool`, a pool of our own with our limit. GLib keeps the idle
//! threads of every shared pool together, GIO's as well, but runs no more of a pool's
//! tasks at once than its limit, and starts a thread when none is idle: GIO's tasks and
//! ours do not wait for each other. A task that panics is caught by the binding
//! (`catch_unwind`), its message printed by the panic hook as anywhere else, and the
//! thread goes on serving the pool.
//!
//! What only the main thread may touch, a window or a panel the answer is for, goes through a
//! thread as [`Carried`].

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use glib::thread_guard::ThreadGuard;

static POOL: OnceLock<Option<glib::ThreadPool>> = OnceLock::new();

/// Runs `work` on the shared pool: short work only, see [`spawn_own`]. Should GLib refuse
/// the pool or the task, the task gets a thread of its own rather than none — a listing
/// that never starts says nothing — and if the system has no thread to give either, it is
/// said in the log.
pub fn spawn(work: impl FnOnce() + Send + 'static) {
    let pool = POOL.get_or_init(|| {
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        glib::ThreadPool::shared(u32::try_from(n).ok())
            .inspect_err(|error| tracing::warn!(%error, "No thread pool; a thread per task"))
            .ok()
    });
    let slot = Arc::new(Mutex::new(Some(work)));
    if let Some(pool) = pool {
        match pool.push(runner(&slot)) {
            Ok(_) => return,
            Err(error) => tracing::warn!(%error, "The pool took no task; a thread of its own"),
        }
    }
    if let Err(error) = std::thread::Builder::new().name("pool".to_owned()).spawn(runner(&slot)) {
        tracing::error!(%error, "No thread for a task; it is not run");
    }
}

/// Runs `work` on a thread of its own, called `name`: an operation, a folder counted, what
/// is put back or undone — work that may take as long as a server keeps it, or a pause the
/// user holds. Should the system refuse a thread, the work runs on the pool rather than not
/// at all.
pub fn spawn_own(name: &str, work: impl FnOnce() + Send + 'static) {
    let slot = Arc::new(Mutex::new(Some(work)));
    if let Err(error) = std::thread::Builder::new().name(name.to_owned()).spawn(runner(&slot)) {
        tracing::warn!(%error, name, "No thread of its own; running on the pool");
        spawn(runner(&slot));
    }
}

/// Runs `work`, which reads what is at `path`: on the shared pool where that is on a disk of this
/// machine, and on a thread of its own, called `name`, where it is far away. A server may never
/// answer, and what is read of it is given up only once somebody goes elsewhere: until then one
/// that had gone silent held a thread of the pool, and on a machine with one processor no folder
/// was read any more, near or far.
///
/// Such a thread opens a connection of its own to gvfs, where one of the pool has it already:
/// 1.3 ms a listing, measured on `localtest://`, which has no network behind it.
pub fn spawn_for(path: &Path, name: &str, work: impl FnOnce() + Send + 'static) {
    if crate::gfile::is_far(path) {
        spawn_own(name, work);
    } else {
        spawn(work);
    }
}

/// What is to run, where it was handed and where it may have to go next: a thread that
/// is refused, and a pool that refuses a task, drop what they were given, so the work
/// waits in `slot` and runs once, wherever it is first taken out.
fn runner<F: FnOnce() + Send + 'static>(
    slot: &Arc<Mutex<Option<F>>>,
) -> impl FnOnce() + Send + use<F> {
    let slot = slot.clone();
    move || {
        if let Some(work) = slot.lock().ok().and_then(|mut slot| slot.take()) {
            work();
        }
    }
}

/// Says that a thread's work is over, by the flag whoever watches it looks at, when it is
/// dropped: however the work ended. Said by the last line of it alone, a panic on the way left a
/// window waiting for the answer for good.
pub struct Over<'a>(pub &'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// What only the thread it was made on may touch, on its way through another one and back:
/// glib's [`ThreadGuard`], but let go of on the way it goes home by itself.
///
/// The guard panics when it is dropped on another thread, and two of them dropped together end
/// the process: a panic within a panic. A thread that returned early, its answer wanted no more,
/// did that to the search's results. Nothing but this makes a guard (`clippy.toml`).
pub struct Carried<T: 'static>(Option<ThreadGuard<T>>);

impl<T: 'static> Carried<T> {
    #[allow(clippy::disallowed_methods)] // The one place.
    pub fn new(value: T) -> Self {
        Self(Some(ThreadGuard::new(value)))
    }

    /// The value, on the thread it was made on; anywhere else this panics.
    pub fn get_ref(&self) -> &T {
        self.0.as_ref().expect("taken only as it is dropped").get_ref()
    }

    /// The value, on the thread it was made on; anywhere else this panics.
    pub fn into_inner(mut self) -> T {
        self.0.take().expect("taken only as it is dropped").into_inner()
    }
}

impl<T: 'static> Drop for Carried<T> {
    fn drop(&mut self) {
        if let Some(guard) = self.0.take()
            && !guard.is_owner()
        {
            glib::idle_add_once(move || drop(guard));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Dropped on a thread, as by one that returned early, what was carried goes home and is let
    /// go of there. glib's own guard panicked, and two of them at once ended the process.
    #[test]
    fn what_a_thread_drops_goes_home() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Noted(Rc<Cell<u32>>);
        impl Drop for Noted {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }

        let let_go = Rc::new(Cell::new(0));
        let both = [(); 2].map(|()| Carried::new(Noted(let_go.clone())));
        // The main loop's part, played by this thread; no other test here runs one.
        let context = glib::MainContext::default();
        let _main = context.acquire().expect("nobody else runs the main loop");
        std::thread::spawn(move || drop(both)).join().expect("nothing panicked");
        assert_eq!(let_go.get(), 0, "let go of on another thread");
        while let_go.get() < 2 {
            context.iteration(true);
        }
    }

    #[test]
    fn every_task_is_run() {
        let (sender, receiver) = mpsc::channel();
        for n in 0..100 {
            let sender = sender.clone();
            spawn(move || sender.send(n).unwrap());
        }
        let mut got: Vec<i32> =
            (0..100).map(|_| receiver.recv_timeout(Duration::from_secs(10)).unwrap()).collect();
        got.sort_unstable();
        assert_eq!(got, (0..100).collect::<Vec<_>>());
    }

    /// `threadpool` put a worker back in the place of one a task had panicked on; GLib's
    /// pool, through the binding, never loses it. The tasks unwind without the panic hook
    /// (`resume_unwind`), so the test prints nothing.
    #[test]
    fn a_task_that_panics_leaves_the_pool_serving() {
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        for _ in 0..n * 2 {
            spawn(|| std::panic::resume_unwind(Box::new("a deliberate panic")));
        }
        let (sender, receiver) = mpsc::channel();
        spawn(move || sender.send(()).unwrap());
        assert!(receiver.recv_timeout(Duration::from_secs(10)).is_ok());
    }

    /// What a server that says nothing holds up is not the pool: with as many folders of it being
    /// read as the pool has threads, one of this machine's is read all the same.
    #[test]
    fn a_silent_server_leaves_the_pool_alone() {
        let far = tempfile::TempDir::new().unwrap();
        let near = tempfile::TempDir::new().unwrap();
        let _mounted = crate::mounts::pretended::mounted_at(far.path());
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let (answer, silence) = mpsc::channel::<()>();
        let silence = Arc::new(Mutex::new(silence));
        for _ in 0..n {
            let silence = silence.clone();
            spawn_for(&far.path().join("folder"), "listing", move || {
                let _ = silence.lock().map(|silence| silence.recv());
            });
        }
        let (sender, receiver) = mpsc::channel();
        spawn_for(near.path(), "listing", move || sender.send(()).unwrap());
        assert!(receiver.recv_timeout(Duration::from_secs(10)).is_ok());
        drop(answer);
    }

    #[test]
    fn work_handed_on_runs_once() {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = runs.clone();
        let slot = Arc::new(Mutex::new(Some(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        runner(&slot)();
        runner(&slot)();
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
