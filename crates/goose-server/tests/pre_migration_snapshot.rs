//! Dedicated process: a daemon start on an old database copies it exactly once,
//! before migrating it, and "Back up now" says when it saved such a copy.
#[path = "support/pre_migration.rs"]
mod support;

use axum::body::Body;
use axum::http::Request;
use permagent::session::spectral_schema::SPECTRAL_LADDER_VERSION;
use tower::ServiceExt;

async fn call(app: &axum::Router, method: &str, uri: &str) -> serde_json::Value {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_database_is_copied_once_and_back_up_now_reports_its_copy() {
    let root = support::isolated_root();
    support::create_v55_profile(root.path()).await;
    let database = root.path().join("spectral/permagent.db");

    // Test 14: one start, one copy.
    let state = support::check_start_and_backup_pass(|| {
        assert_eq!(support::stored_version(&database), SPECTRAL_LADDER_VERSION);
        let (dailies, others) = support::spectral_copies(root.path());
        assert!(dailies.is_empty(), "test 14: {dailies:?}");
        assert_eq!(others.len(), 1, "test 14: {others:?}");
        support::assert_is_v55_copy(&others[0]);
    })
    .await;

    // Test 17: "Back up now" while the database is below the top. In one
    // transaction, because the loop's own first pass can still be to come: it
    // would copy a database without a version.
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(
            "BEGIN;
             DELETE FROM schema_version;
             INSERT INTO schema_version (version) VALUES (55);
             COMMIT;",
        )
        .unwrap();
    // A made-up Brain file, for a routine copy in the same answer.
    let brain = root.path().join("brain");
    std::fs::create_dir_all(&brain).unwrap();
    rusqlite::Connection::open(brain.join("recognition.db"))
        .unwrap()
        .execute_batch("CREATE TABLE made_up (id INTEGER);")
        .unwrap();
    let app = permagent_daemon::routes::backup::routes(state);
    let result = call(&app, "POST", "/api/backups/run").await;

    let spectral = &result["spectral"];
    assert_eq!(spectral["status"], "ok", "test 17: {result}");
    let copy = &spectral["pre_migration"];
    assert_eq!(copy["version"], 55, "test 17: {result}");
    assert_eq!(copy["top"], SPECTRAL_LADDER_VERSION, "test 17: {result}");
    assert_eq!(copy["filename"], spectral["filename"], "test 17: {result}");
    let saved = root
        .path()
        .join("backups/spectral")
        .join(copy["filename"].as_str().unwrap());
    assert_eq!(support::stored_version(&saved), 55, "test 17: {result}");
    // A routine copy keeps the shape its readers know.
    let recognition = &result["brain_recognition"];
    assert_eq!(recognition["status"], "ok", "test 17: {result}");
    assert!(
        recognition.get("pre_migration").is_none(),
        "test 17: {result}"
    );

    let list = call(&app, "GET", "/api/backups").await;
    let listed = list["snapshots"].as_array().unwrap();
    assert!(!listed.is_empty(), "test 17: {list}");
    assert!(
        listed.iter().all(|s| s["db"] != "spectral/permagent.db"),
        "test 17: {list}"
    );
}
