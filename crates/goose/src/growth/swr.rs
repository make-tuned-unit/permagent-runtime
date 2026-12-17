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
    value: Option<(Instant, V)>,
    inflight: Option<watch::Receiver<bool>>,
}

/// A keyed cache of the last computed answer. See the module documentation.
pub struct StaleCache<V> {
    cells: Mutex<HashMap<String, Cell<V>>>,
}

impl<V: Clone + Send + 'static> StaleCache<V> {
    pub fn new() -> Self {
        Self {
            cells: Mutex::new(HashMap::new()),
        }
    }

    /// The answer for `key`.
    ///
    /// * Younger than `fresh`: returned as is.
    /// * Older than `fresh` but younger than `max_stale`: returned as is, and
    ///   one background refresh is started if none is running.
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
            });
            let age_and_value = cell.value.as_ref().map(|(at, v)| (at.elapsed(), v.clone()));
            match age_and_value {
                Some((age, v)) if age < fresh => return Some(v),
                Some((age, v)) if age < max_stale => {
                    if cell.inflight.is_none() {
                        cell.inflight = Some(self.spawn_refresh(key, compute));
                    }
                    return Some(v);
                }
                _ => {}
            }
            match &cell.inflight {
                Some(rx) => rx.clone(),
                None => {
                    let rx = self.spawn_refresh(key, compute);
                    cell.inflight = Some(rx.clone());
                    rx
                }
            }
        };
        // Resolves when the refresh ends, success or not (the sender is dropped).
        let _ = waiting.wait_for(|done| *done).await;
        let cells = self.cells.lock().unwrap_or_else(|e| e.into_inner());
        cells
            .get(key)
            .and_then(|cell| cell.value.as_ref())
            .map(|(_, v)| v.clone())
    }

    fn spawn_refresh<F, Fut>(self: &Arc<Self>, key: &str, compute: F) -> watch::Receiver<bool>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Option<V>> + Send + 'static,
    {
        let (tx, rx) = watch::channel(false);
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
            let computed = tokio::spawn(compute()).await.ok().flatten();
            drop(permit);
            {
                let mut cells = this.cells.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(cell) = cells.get_mut(&key) {
                    if let Some(v) = computed {
                        // Aged from when the read began, not when it ended.
                        cell.value = Some((started, v));
                    }
                    cell.inflight = None;
                }
            }
            let _ = tx.send(true);
        });
        rx
    }

    /// Forget everything cached for keys `matches` accepts.
    pub fn invalidate(&self, matches: impl Fn(&str) -> bool) {
        let mut cells = self.cells.lock().unwrap_or_else(|e| e.into_inner());
        for (key, cell) in cells.iter_mut() {
            if matches(key) {
                cell.value = None;
            }
        }
    }
}

impl<V: Clone + Send + 'static> Default for StaleCache<V> {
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
}
