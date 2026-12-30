//! Dedicated process: a daily younger than 20 hours does not stop the copy taken
//! before a migration.
#[path = "support/pre_migration.rs"]
mod support;

#[tokio::test(flavor = "multi_thread")]
async fn a_recent_daily_does_not_stop_the_copy() {
    let root = support::isolated_root();
    support::create_v55_profile(root.path()).await;

    // Test 15. The daily is made by hand: a real backup of a v55 database would
    // itself be the pre-migration copy.
    let copies = root.path().join("backups/spectral");
    std::fs::create_dir_all(&copies).unwrap();
    let daily = copies.join(format!(
        "permagent-{}-daily.db",
        (chrono::Utc::now() - chrono::Duration::hours(1)).format("%Y%m%dT%H%M%SZ")
    ));
    std::fs::write(&daily, b"made up").unwrap();

    let _state = support::check_start_and_backup_pass(|| {
        let (dailies, others) = support::spectral_copies(root.path());
        assert_eq!(dailies, std::slice::from_ref(&daily), "test 15");
        assert_eq!(others.len(), 1, "test 15: {others:?}");
        support::assert_is_v55_copy(&others[0]);
    })
    .await;
}
