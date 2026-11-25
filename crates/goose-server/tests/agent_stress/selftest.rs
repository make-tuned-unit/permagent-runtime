//! The harness proves its own isolation before any agent scenario is trusted.

use permagent_stress::{scenario, Spec};

#[test]
fn guard_pins_home_data_root_and_scrubs_the_environment() {
    scenario!(Spec::new("harness", 5, 60), |sb| async move {
        let home = std::env::var("HOME").unwrap();
        let data = std::env::var("PERMAGENT_PATH_ROOT").unwrap();
        let real = std::env::var("STRESS_REAL_HOME").unwrap();
        assert_ne!(home, real);
        assert_eq!(PathBuf::from(&data), sb.data_root());
        assert!(!data.contains("/.permagent"));
        assert!(std::env::var("ANTHROPIC_API_KEY").is_err());
        assert_eq!(std::env::var("OLLAMA_HOST").unwrap(), "http://127.0.0.1:9");
        // The library resolves the sandbox root, not the real one.
        assert_eq!(permagent::config::paths::Paths::data_dir(), sb.data_root());
        assert!(permagent::config::base::real_side_effects_forbidden());
    });
}

use std::path::PathBuf;

#[test]
fn an_unstubbed_external_binary_is_recorded_and_refused() {
    scenario!(Spec::new("harness", 3, 60), |sb| async move {
        sb.allow_shim("osascript");
        let out = std::process::Command::new("osascript")
            .arg("-e")
            .arg("tell application \"Calendar\" to quit")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(97), "the shim must refuse");
        let calls = sb.shim_calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].starts_with("osascript\t"));
    });
}

#[test]
fn seeded_shuffle_is_reproducible_and_a_permutation() {
    scenario!(Spec::new("harness", 20, 60), |sb| async move {
        let mut a: Vec<u32> = (0..50).collect();
        let mut b = a.clone();
        sb.shuffle(&mut a);
        let sb2 = permagent_stress_clone_seed(sb.seed);
        sb2.shuffle(&mut b);
        assert_eq!(a, b);
        let mut sorted = a.clone();
        sorted.sort();
        assert_eq!(sorted, (0..50).collect::<Vec<u32>>());
    });
}

fn permagent_stress_clone_seed(seed: u64) -> permagent_stress::Sandbox {
    permagent_stress::Sandbox::for_seed(seed)
}
