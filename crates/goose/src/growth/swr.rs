//! Serve the last answer at once, refresh it in the background.
//!
//! Grow's boards read figures that cost seconds on a project holding a million
//! analytics rows (the traffic segment, the events a site sent lately) yet move
//! only by a page view or two in a few minutes. A [`StaleCache`] keeps the last
//! answer per key and hands it back immediately; when it is older than `fresh`
//! one refresh runs in the background, shared by every caller that arrives
//! meanwhile. Only a key that has never been computed makes a caller wait, and
//! then every waiter shares the one computation.
//!
//! Refreshes hold one permit of [`crate::app_views::analytics_read_permits`],
//! the bound the stats endpoint and the growth diagnosis already share, so a
//! refresh can queue behind them but can never add to a pile of table scans.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

struct Cell<V> {
    /// When the read began, the value, and `marks` as the read began.
    value: Option<(Instant, V, u64)>,
    inflight: Option<Inflight<V>>,
    /// Bumped by `invalidate`: a refresh that began before it never stores.
    generation: u64,
    /// Bumped by `mark_stale`: a value read before it is served but refreshed.
    marks: u64,
    next_run: u64,
}

struct Inflight<V> {
    run: u64,
    rx: watch::Receiver<Option<Option<V>>>,
}

/// A keyed cache of the last computed answer. See the module documentation.
pub struct StaleCache<V> {
    cells: Mutex<HashMap<String, Cell<V>>>,
}

impl<V: Clone + Send + Sync + 'static> StaleCache<V> {
    pub fn new() -> Self {
        Self {
            cells: Mutex::new(HashMap::new()),
        }
    }

    /// The answer for `key`.
    ///
    /// * Younger than `fresh` (and not marked stale since it was read):
    ///   returned as is.
    /// * Otherwise, younger than `max_stale`: returned as is, and one
    ///   background refresh is started if none is running for the current
    ///   generation.
    /// * Absent or older than `max_stale`: computed now (joining a computation
    ///   already running for the key). `None` when that computation fails.
    ///
    /// `compute` returning `None` is a failure: it is never stored, and the
    /// previous answer (if any) keeps being served.
    pub async fn get<F, Fut>(
        self: &Arc<Self>,
        key: &str,
        fresh: Duration,
        max_stale: Duration,
        compute: F,
    ) -> Option<V>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Option<V>> + Send + 'static,
    {
        let mut waiting = {
            let mut cells = self.cells.lock().unwrap_or_else(|e| e.into_inner());
            let cell = cells.entry(key.to_string()).or_insert(Cell {
                value: None,
                inflight: None,
                generation: 0,
                marks: 0,
                next_run: 0,
            });
            let held = cell
                .value
                .as_ref()
                .map(|(at, v, marks)| (at.elapsed(), v.clone(), *marks == cell.marks));
            match held {
                Some((age, v, current)) if age < fresh && current => return Some(v),
                Some((age, v, _)) if age < max_stale => {
                    if cell.inflight.is_none() {
                        let rx = self.spawn_refresh(key, cell, compute);
                        cell.inflight = Some(rx);
                    }
                    return Some(v);
                }
                _ => {}
            }
            match &cell.inflight {
                Some(running) => running.rx.clone(),
                None => {
                    let running = self.spawn_refresh(key, cell, compute);
                    let rx = running.rx.clone();
                    cell.inflight = Some(running);
                    rx
                }
            }
        };
        // The result of the run this caller joined, even if an invalidation
        // arrived meanwhile: the caller asked before it.
        let outcome = waiting
            .wait_for(|done| done.is_some())
            .await
            .map(|done| done.clone().flatten());
        outcome.unwrap_or(None)
    }

    fn spawn_refresh<F, Fut>(
        self: &Arc<Self>,
        key: &str,
        cell: &mut Cell<V>,
        compute: F,
    ) -> Inflight<V>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Option<V>> + Send + 'static,
    {
        let (tx, rx) = watch::channel(None);
        let run = cell.next_run;
        cell.next_run += 1;
        let (generation, marks) = (cell.generation, cell.marks);
        let this = Arc::clone(self);
        let key = key.to_string();
        tokio::spawn(async move {
            let permit = crate::app_views::analytics_read_permits()
                .clone()
                .acquire_owned()
                .await
                .ok();
            // Its own task so a panic in the work still clears `inflight`.
            let started = Instant::now();
            // Bounded like the stats endpoint's reads: a refresh that hangs
            // must not hold a permit (and block every later refresh) forever.
            let mut work = tokio::spawn(compute());
            let computed =
                match tokio::time::timeout(crate::app_views::ANALYTICS_READ_LIMIT, &mut work).await
                {
                    Ok(joined) => joined.ok().flatten(),
                    Err(_) => {
                        // The permit is held until the aborted task has ended, so
                        // a later refresh cannot overlap its database statement.
                        work.abort();
                        let _ = work.await;
                        None
                    }
                };
            drop(permit);
            {
                let mut cells = this.cells.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(cell) = cells.get_mut(&key) {
                    if let Some(v) = &computed {
                        // Aged from when the read began. Dropped when an
                        // invalidation arrived since: it read older data.
                        if cell.generation == generation {
                            cell.value = Some((started, v.clone(), marks));
                        }
                    }
                    if cell.inflight.as_ref().is_some_and(|i| i.run == run) {
                        cell.inflight = None;
                    }
                }
            }
            let _ = tx.send(Some(computed));
        });
        Inflight { run, rx }
    }

    /// Forget everything cached for keys `matches` accepts, and stop callers
    /// joining a refresh that began before this call.
    pub fn invalidate(&self, matches: impl Fn(&str) -> bool) {
        let mut cells = self.cells.lock().unwrap_or_else(|e| e.into_inner());
        for (key, cell) in cells.iter_mut() {
            if matches(key) {
                cell.value = None;
                cell.generation += 1;
                cell.inflight = None;
            }
        }
    }

    /// Keep what is cached for keys `matches` accepts but treat it as out of
    /// date: the next caller gets it at once and starts a refresh.
    pub fn mark_stale(&self, matches: impl Fn(&str) -> bool) {
        let mut cells = self.cells.lock().unwrap_or_else(|e| e.into_inner());
        for (key, cell) in cells.iter_mut() {
            if matches(key) {
                cell.marks += 1;
            }
        }
    }
}

impl<V: Clone + Send + Sync + 'static> Default for StaleCache<V> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const LONG: Duration = Duration::from_secs(3600);

    #[tokio::test]
    async fn concurrent_first_callers_share_one_computation() {
        let cache = Arc::new(StaleCache::<u32>::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let (cache, runs) = (cache.clone(), runs.clone());
            handles.push(tokio::spawn(async move {
                cache
                    .get("k", LONG, LONG, move || async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        Some(7)
                    })
                    .await
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), Some(7));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_stale_answer_is_served_at_once_and_refreshed_once() {
        let cache = Arc::new(StaleCache::<u32>::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let first = cache.get("k", LONG, LONG, || async { Some(1) }).await;
        assert_eq!(first, Some(1));
        // Expired for `fresh = 0` but still within `max_stale`.
        let mut seen = Vec::new();
        for _ in 0..5 {
            let runs = runs.clone();
            seen.push(
                cache
                    .get("k", Duration::ZERO, LONG, move || async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        Some(2)
                    })
                    .await,
            );
        }
        assert!(seen.iter().all(|v| *v == Some(1)), "stale value served");
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "one shared refresh");
        let after = cache.get("k", LONG, LONG, || async { Some(3) }).await;
        assert_eq!(after, Some(2), "the refresh replaced the answer");
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_old_answer() {
        let cache = Arc::new(StaleCache::<u32>::new());
        cache.get("k", LONG, LONG, || async { Some(1) }).await;
        cache
            .get("k", Duration::ZERO, LONG, || async { None })
            .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let v = cache.get("k", LONG, LONG, || async { Some(9) }).await;
        assert_eq!(v, Some(1));
    }

    #[tokio::test]
    async fn a_refresh_that_began_before_an_invalidation_is_not_stored() {
        let cache = Arc::new(StaleCache::<u32>::new());
        let slow = {
            let cache = cache.clone();
            tokio::spawn(async move {
                cache
                    .get("k", LONG, LONG, || async {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        Some(1)
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        cache.invalidate(|k| k == "k");
        // A caller after the invalidation starts its own computation.
        let fresh = cache.get("k", LONG, LONG, || async { Some(2) }).await;
        assert_eq!(fresh, Some(2));
        // The older run finishes for the caller that joined it, but cannot
        // replace the newer value.
        assert_eq!(slow.await.unwrap(), Some(1));
        tokio::time::sleep(Duration::from_millis(50)).await;
        let held = cache.get("k", LONG, LONG, || async { Some(3) }).await;
        assert_eq!(held, Some(2));
    }

    #[tokio::test]
    async fn a_marked_value_is_served_once_more_and_refreshed() {
        let cache = Arc::new(StaleCache::<u32>::new());
        cache.get("k", LONG, LONG, || async { Some(1) }).await;
        cache.mark_stale(|k| k == "k");
        let served = cache.get("k", LONG, LONG, || async { Some(2) }).await;
        assert_eq!(served, Some(1), "kept, not dropped");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let after = cache.get("k", LONG, LONG, || async { Some(3) }).await;
        assert_eq!(
            after,
            Some(2),
            "the refresh replaced it, and it is fresh again"
        );
    }
}
