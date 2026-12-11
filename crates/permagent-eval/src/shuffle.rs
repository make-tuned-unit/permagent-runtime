//! Deterministic task-order shuffle for paired benchmark arms (Astra review
//! 2026-10-07, measurement protocol §8: interleave arms and randomize task
//! order so disk deterioration does not always hit the same projects).

use crate::task::Task;

/// Fisher–Yates shuffle keyed by `seed` (SplitMix64). Stable for a given seed;
/// `seed` is recorded in the report so the order is reproducible.
pub fn shuffle_tasks(tasks: &mut [Task], seed: u64) {
    if tasks.len() <= 1 {
        return;
    }
    let mut state = seed;
    for i in (1..tasks.len()).rev() {
        state = splitmix64(state);
        let j = (state as usize) % (i + 1);
        tasks.swap(i, j);
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{Task, TaskSpec};

    fn task(id: &str) -> Task {
        Task {
            dir: std::path::PathBuf::from(id),
            spec: TaskSpec {
                id: id.to_string(),
                title: id.to_string(),
                category: "classic".to_string(),
                prompt: "x".to_string(),
                recipe: crate::task::DEFAULT_RECIPE.to_string(),
                test: vec!["true".to_string()],
                harness_timeout_secs: None,
                oracle_timeout_secs: None,
                max_turns: None,
                deliverables: vec![],
                selection_check: None,
            },
        }
    }

    #[test]
    fn m1_shuffle_is_deterministic_for_a_seed() {
        let ids: Vec<String> = (0..12).map(|i| format!("t{i}")).collect();
        let mut a = ids.iter().map(|id| task(id)).collect::<Vec<_>>();
        let mut b = ids.iter().map(|id| task(id)).collect::<Vec<_>>();
        shuffle_tasks(&mut a, 42);
        shuffle_tasks(&mut b, 42);
        assert_eq!(
            a.iter().map(|t| t.spec.id.as_str()).collect::<Vec<_>>(),
            b.iter().map(|t| t.spec.id.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn m1_shuffle_changes_order_and_differs_by_seed() {
        let base: Vec<Task> = ["a", "b", "c", "d", "e", "f"]
            .iter()
            .map(|id| task(id))
            .collect();
        let mut one = base.clone();
        let mut two = base.clone();
        shuffle_tasks(&mut one, 1);
        shuffle_tasks(&mut two, 2);
        let ids_one = one.iter().map(|t| t.spec.id.clone()).collect::<Vec<_>>();
        let ids_two = two.iter().map(|t| t.spec.id.clone()).collect::<Vec<_>>();
        assert_ne!(ids_one, ["a", "b", "c", "d", "e", "f"]);
        assert_ne!(ids_one, ids_two);
    }
}
