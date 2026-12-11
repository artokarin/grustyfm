// SPDX-License-Identifier: GPL-3.0-or-later

//! The shared pool, and threads of their own for what may take without bound.
//!
//! The pool is sized to the processors, and a folder's listing waits for a thread of it:
//! one task that waits for as long as it likes — a walk of a tree, a server's round trips —
//! holds a thread a listing needs, and a few of them leave none. Those go to [`spawn_own`].

use std::sync::{Arc, Mutex, OnceLock};
use threadpool::ThreadPool;

static POOL: OnceLock<ThreadPool> = OnceLock::new();

/// Runs a closure on the global thread pool: short work only, see [`spawn_own`].
pub fn spawn(f: impl FnOnce() + Send + 'static) {
    POOL.get_or_init(|| {
        let n = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        ThreadPool::new(n)
    })
    .execute(f);
}

/// Runs `work` on a thread of its own, called `name`: an operation, a folder counted, what
/// is put back or undone — work that may take as long as a server keeps it, or a pause the
/// user holds. Should the system refuse a thread, the work runs on the pool rather than not
/// at all.
pub fn spawn_own(name: &str, work: impl FnOnce() + Send + 'static) {
    let work = Arc::new(Mutex::new(Some(work)));
    let fallback = work.clone();
    let spawned = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
        if let Some(work) = work.lock().ok().and_then(|mut slot| slot.take()) {
            work();
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, name, "No thread of its own; running on the pool");
        spawn(move || {
            if let Some(work) = fallback.lock().ok().and_then(|mut slot| slot.take()) {
                work();
            }
        });
    }
}
