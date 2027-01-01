//! Dedicated process: a start that has nothing to migrate takes a daily.
#[path = "support/pre_migration.rs"]
mod support;

use permagent::session::spectral_schema::SPECTRAL_LADDER_VERSION;
use permagent::session::SessionManager;

#[tokio::test(flavor = "multi_thread")]
async fn a_current_database_gets_a_daily() {
    let root = support::isolated_root();
    support::create_v55_profile(root.path()).await;

    // Test 16. Opening the database migrates it, and leaves a recent copy that
    // would stand in for the daily.
    let manager = SessionManager::new(root.path().join("spectral"));
    let pool = manager.pool_clone().await.unwrap();
    // Every opening of the store creates this table again. So only a copy from
    // before the daemon opened it lacks the table: one that the hourly loop took,
    // because the start had missed it, has it.
    sqlx::query("DROP TABLE rlm_context")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    std::fs::remove_dir_all(root.path().join("backups")).unwrap();

    let _state = support::check_start_and_backup_pass(|| {
        let (dailies, others) = support::spectral_copies(root.path());
        assert_eq!(dailies.len(), 1, "test 16: {dailies:?}");
        assert_eq!(
            support::stored_version(&dailies[0]),
            SPECTRAL_LADDER_VERSION,
            "test 16"
        );
        assert!(
            !support::has_table(&dailies[0], "rlm_context"),
            "test 16: not the copy of the start"
        );
        assert!(others.is_empty(), "test 16: {others:?}");
    })
    .await;

    let database = root.path().join("spectral/permagent.db");
    assert!(support::has_table(&database, "rlm_context"), "test 16");
}
