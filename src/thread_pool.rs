// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::OnceLock;
use threadpool::ThreadPool;

static POOL: OnceLock<ThreadPool> = OnceLock::new();

/// Runs a closure on the global thread pool.
pub fn spawn(f: impl FnOnce() + Send + 'static) {
    POOL.get_or_init(|| {
        let n = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        ThreadPool::new(n)
    })
    .execute(f);
}
