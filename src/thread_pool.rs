// SPDX-License-Identifier: GPL-3.0-or-later

//! The shared pool, and threads of their own for what may take without bound.
//!
//! The pool is sized to the processors, and a folder's listing waits for a thread of it:
//! one task that waits for as long as it likes — a walk of a tree, a server's round trips —
//! holds a thread a listing needs, and a few of them leave none. Those go to [`spawn_own`].
//!
//! It is GLib's `GThreadPool`, a pool of our own with our limit. GLib keeps the idle
//! threads of every shared pool together, GIO's as well, but runs no more of a pool's
//! tasks at once than its limit, and starts a thread when none is idle: GIO's tasks and
//! ours do not wait for each other. A task that panics is caught by the binding
//! (`catch_unwind`), its message printed by the panic hook as anywhere else, and the
//! thread goes on serving the pool.

use std::sync::{Arc, Mutex, OnceLock};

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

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
