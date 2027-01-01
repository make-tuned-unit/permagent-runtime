//! Activity during the first database open. No task, notification or timer is
//! needed in clients such as the CLI which never read these counters.
use std::sync::atomic::{AtomicUsize, Ordering};

static COPIES: AtomicUsize = AtomicUsize::new(0);
static UPDATES: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct Activity(&'static AtomicUsize);

impl Activity {
    fn begin(counter: &'static AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }

    pub(crate) fn copying() -> Self {
        Self::begin(&COPIES)
    }

    pub(crate) fn updating() -> Self {
        Self::begin(&UPDATES)
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn step() -> &'static str {
    if UPDATES.load(Ordering::Relaxed) > 0 {
        "updating_database"
    } else if COPIES.load(Ordering::Relaxed) > 0 {
        "copying_database"
    } else {
        "opening"
    }
}
