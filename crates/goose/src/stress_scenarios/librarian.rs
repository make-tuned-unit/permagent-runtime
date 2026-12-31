//! Stress scenarios: librarian batch loop. Included as a child module of
//! `agents::platform_extensions::librarian` so it can reach the private
//! `run_batch_core`. No model, no Brain: the `BatchOps` fake is the seam.

use super::*;
use permagent_stress::{scenario, Spec};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Hard bound for hang-type bugs: a loop that lists more than this many pages
/// has not terminated.
const MAX_LIST_CALLS: usize = 200;

struct QueueOps {
    /// (id, poison). Undescribed order is insertion order.
    items: Vec<(String, bool)>,
    done: Mutex<HashSet<String>>,
    list_calls: AtomicUsize,
    describe_calls: AtomicUsize,
    failures: Mutex<Vec<String>>,
}

impl QueueOps {
    fn new(good: usize, poison_first: usize) -> Self {
        let mut items = Vec::new();
        for i in 0..poison_first {
            items.push((format!("poison-{i:03}"), true));
        }
        for i in 0..good {
            items.push((format!("good-{i:03}"), false));
        }
        Self {
            items,
            done: Mutex::new(HashSet::new()),
            list_calls: AtomicUsize::new(0),
            describe_calls: AtomicUsize::new(0),
            failures: Mutex::new(Vec::new()),
        }
    }
    fn described(&self) -> usize {
        self.done.lock().unwrap().len()
    }
}

#[async_trait]
impl BatchOps for QueueOps {
    async fn list_undescribed_ids(&self, limit: usize) -> Result<Vec<String>, String> {
        let n = self.list_calls.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(
            n <= MAX_LIST_CALLS,
            "BOUND EXCEEDED: the batch loop listed the queue {n} times without terminating \
             ({} describe calls, {} failures recorded)",
            self.describe_calls.load(Ordering::SeqCst),
            self.failures.lock().unwrap().len()
        );
        let done = self.done.lock().unwrap();
        Ok(self
            .items
            .iter()
            .filter(|(id, _)| !done.contains(id))
            .take(limit)
            .map(|(id, _)| id.clone())
            .collect())
    }
    async fn describe(&self, id: &str) -> Result<bool, String> {
        self.describe_calls.fetch_add(1, Ordering::SeqCst);
        let poison = self.items.iter().any(|(i, p)| i == id && *p);
        if poison {
            return Err(format!("malformed model output for {id}"));
        }
        self.done.lock().unwrap().insert(id.to_string());
        Ok(true)
    }
    fn on_describe_failed(&self, error: &str) {
        self.failures.lock().unwrap().push(error.to_string());
    }
}

#[derive(Default)]
struct MemStore(Mutex<BatchCheckpoint>);
impl CheckpointStore for MemStore {
    fn load(&self) -> BatchCheckpoint {
        self.0.lock().unwrap().clone()
    }
    fn save(&self, cp: &BatchCheckpoint) {
        *self.0.lock().unwrap() = cp.clone();
    }
}

/// L1: 100 healthy memories => 100 described, checkpoint complete, nothing pending.
#[test]
fn l1_healthy_queue_is_fully_described_and_checkpointed() {
    scenario!(Spec::new("librarian", 10, 60), |_sb| async move {
        let ops = QueueOps::new(100, 0);
        let store = MemStore::default();
        let out = run_batch_core(&ops, BatchConfig::default(), &store).await.unwrap();
        assert_eq!(out.described, 100);
        assert!(!out.more_pending && !out.stopped_at_cap);
        assert_eq!(ops.described(), 100);
        let cp = store.load();
        assert!(cp.complete && !cp.run_in_progress);
        assert_eq!(cp.described_total, 100);
    });
}

/// Precondition for the poison bug: fewer poison rows than a page ends the loop
/// via the short-page exit, the good rows are described and failures are counted.
#[test]
fn l2a_poison_rows_below_one_page_terminate_and_good_rows_are_described() {
    scenario!(Spec::new("librarian", 5, 60), |_sb| async move {
        // 3 poison + 5 good = 8 rows < page size 20.
        let ops = QueueOps::new(5, 3);
        let store = MemStore::default();
        let out = run_batch_core(&ops, BatchConfig::default(), &store).await.unwrap();
        assert_eq!(out.described, 5);
        assert_eq!(ops.failures.lock().unwrap().len(), 3, "each failure recorded once");
        assert!(out.more_pending, "poison rows stay undescribed and are reported as pending");
    });
}

/// L2: 25 memories where the first 20 always error => the loop must terminate,
/// the 5 good ones described, each failure counted once.
#[test]
#[ignore = "known-broken: librarian.rs:1099 (a full page of failing head-of-queue ids is re-listed forever; only a short page ends the loop)"]
fn l2_twenty_poison_ids_at_the_head_do_not_loop_forever() {
    scenario!(Spec::new("librarian", 5, 120), |_sb| async move {
        let ops = QueueOps::new(5, 20);
        let store = MemStore::default();
        let out = run_batch_core(&ops, BatchConfig::default(), &store).await.unwrap();
        assert_eq!(out.described, 5, "the 5 good memories behind the poison page are described");
        assert_eq!(ops.failures.lock().unwrap().len(), 20, "each failure counted once");
    });
}

/// L3: exactly 20 poison ids plus 1 good => terminates inside a bounded time.
#[test]
#[ignore = "known-broken: librarian.rs:1099 (exactly one full page of poison ids: ids.len() >= page_size, same ids re-listed, no per-memory failure memo, no sleep)"]
fn l3_exactly_one_page_of_poison_terminates() {
    scenario!(Spec::new("librarian", 5, 120), |_sb| async move {
        let ops = QueueOps::new(1, 20);
        let store = MemStore::default();
        let res = run_batch_core(&ops, BatchConfig::default(), &store).await;
        assert!(res.is_ok());
        assert!(ops.list_calls.load(Ordering::SeqCst) <= 10, "loop terminated promptly");
    });
}

/// L7: malformed model outputs (json, labelled text, fenced, prose, empty, huge):
/// either a well-formed description or a counted failure; never a panic, never garbage.
#[test]
fn l7_malformed_model_output_yields_a_valid_description_or_nothing() {
    scenario!(Spec::new("librarian", 50, 60), |sb| async move {
        let mut cases: Vec<String> = vec![
            r#"{"facts":"Alice booked the Lisbon trip for May","terms":["Alice","Lisbon","trip"],"categories":["travel","plans"]}"#.into(),
            "FACTS: Alice booked the Lisbon trip for May.\nTERMS: Alice, Lisbon, trip, May\nCATEGORIES: travel, plans".into(),
            "```\nFACTS: Alice booked the Lisbon trip for May.\nTERMS: Alice, Lisbon, trip\nCATEGORIES: travel\n```".into(),
            "Sure! Here is a description: Alice booked the Lisbon trip for May and will fly out early.".into(),
            String::new(),
            "x".repeat(1_000_000),
            "{\"facts\": \"truncated json".into(),
        ];
        sb.shuffle(&mut cases);
        for raw in &cases {
            let got = parse_structured_description(raw).or_else(|| salvage_structured_description(raw));
            if let Some(d) = got {
                assert!(!d.trim().is_empty());
                assert!(!d.contains("```"), "fence leaked into the stored description: {d:.80}");
                assert!(!d.starts_with('{'), "raw JSON stored as the description: {d:.80}");
                assert!(d.chars().count() < 10_000, "unbounded description stored");
            }
        }
    });
}
