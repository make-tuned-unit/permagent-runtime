//! Native storage health scanner.
//!
//! Deterministic filesystem scanning for cleanup opportunities. No shell
//! commands, no agent involvement in data production. The agent narrates
//! results; it doesn't produce them.

pub mod classify;
pub mod inuse;
pub mod kept;
pub mod ledger;
pub mod safety;
pub mod scanner;
pub mod size;

use crate::events;
use scanner::{CategoryStats, ScanContext, ScanFinding, ScanResult};
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

/// The first names of a list, and how many more there are.
pub fn listed(names: &[String], most: usize) -> String {
    let shown = names.iter().take(most).map(String::as_str);
    let shown = shown.collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(most) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// Run a full storage scan across all categories.
/// Emits progress events on the event bus for each category.
pub async fn run_scan() -> ScanResult {
    run_scan_with(Arc::new(ScanContext::production())).await
}

/// Run a scan against an explicit context. The public [`run_scan`] resolves the
/// production context (the user's in-use window, the real `lsof` probe) HERE,
/// at the impure edge, and hands it down — no scan body reads global state.
pub async fn run_scan_with(ctx: Arc<ScanContext>) -> ScanResult {
    let run_id = Uuid::now_v7().to_string();
    let mut all_findings: Vec<ScanFinding> = Vec::new();
    let mut categories: HashMap<String, CategoryStats> = HashMap::new();
    let mut counter: u32 = 0;

    // Emit scan started
    events::emit(events::PermagentEvent::new(
        events::PermagentEventType::Activity,
        serde_json::json!({
            "channel": "storage_scan",
            "event": { "type": "scan_started", "run_id": &run_id }
        }),
    ));

    // Category 1: Dev caches
    let dev = {
        let ctx = Arc::clone(&ctx);
        tokio::task::spawn_blocking(move || {
            let mut c = counter;
            let f = scanner::scan_dev_caches(&ctx, &mut c);
            (f, c)
        })
    }
    .await
    .unwrap_or_default();
    counter = dev.1;
    emit_category_complete("Dev Caches", &dev.0, &run_id);
    all_findings.extend(dev.0);

    // Category 2: App caches
    let app = {
        let ctx = Arc::clone(&ctx);
        tokio::task::spawn_blocking(move || {
            let mut c = counter;
            let f = scanner::scan_app_caches(&ctx, &mut c);
            (f, c)
        })
    }
    .await
    .unwrap_or_default();
    counter = app.1;
    emit_category_complete("App Caches", &app.0, &run_id);
    all_findings.extend(app.0);

    // Category 3: Xcode DerivedData
    let xcode = {
        let ctx = Arc::clone(&ctx);
        tokio::task::spawn_blocking(move || {
            let mut c = counter;
            let f = scanner::scan_xcode_derived(&ctx, &mut c);
            (f, c)
        })
    }
    .await
    .unwrap_or_default();
    counter = xcode.1;
    emit_category_complete("Build Artifacts", &xcode.0, &run_id);
    all_findings.extend(xcode.0);

    // Category 4: Stale downloads
    let stale = {
        let ctx = Arc::clone(&ctx);
        tokio::task::spawn_blocking(move || {
            let mut c = counter;
            let f = scanner::scan_stale_downloads(&ctx, &mut c);
            (f, c)
        })
    }
    .await
    .unwrap_or_default();
    counter = stale.1;
    emit_category_complete("Old Downloads", &stale.0, &run_id);
    all_findings.extend(stale.0);

    // Category 5: Large user files
    let large = {
        let ctx = Arc::clone(&ctx);
        tokio::task::spawn_blocking(move || {
            let mut c = counter;
            let f = scanner::scan_large_user_files(&ctx, &mut c);
            (f, c)
        })
    }
    .await
    .unwrap_or_default();
    let _ = counter; // suppress unused warning
    emit_category_complete("Large User Files", &large.0, &run_id);
    all_findings.extend(large.0);

    // Merged before anything is counted or stored: the numbers and the list
    // must describe the same rows.
    let all_findings = scanner::one_row_per_path(all_findings);
    for key in [
        "dev_cache",
        "app_cache",
        "build_artifact",
        "stale_file",
        "large_file",
    ] {
        record_category(&mut categories, key, &all_findings);
    }
    let total_bytes: u64 = all_findings.iter().map(|f| f.size_bytes).sum();

    // Emit scan complete
    events::emit(events::PermagentEvent::new(
        events::PermagentEventType::Activity,
        serde_json::json!({
            "channel": "storage_scan",
            "event": {
                "type": "scan_complete",
                "run_id": &run_id,
                "total_findings": all_findings.len(),
                "total_bytes": total_bytes,
            }
        }),
    ));

    ScanResult {
        run_id,
        findings: all_findings,
        categories,
        total_bytes,
    }
}

fn emit_category_complete(label: &str, findings: &[ScanFinding], run_id: &str) {
    let total: u64 = findings.iter().map(|f| f.size_bytes).sum();
    events::emit(events::PermagentEvent::new(
        events::PermagentEventType::Activity,
        serde_json::json!({
            "channel": "storage_scan",
            "event": {
                "type": "category_complete",
                "run_id": run_id,
                "category": label,
                "count": findings.len(),
                "total_bytes": total,
            }
        }),
    ));
}

fn record_category(map: &mut HashMap<String, CategoryStats>, key: &str, findings: &[ScanFinding]) {
    let sizes = findings
        .iter()
        .filter(|f| f.finding_type == key)
        .map(|f| f.size_bytes);
    map.insert(
        key.to_string(),
        CategoryStats {
            count: sizes.clone().count() as u64,
            total_bytes: sizes.sum(),
        },
    );
}
