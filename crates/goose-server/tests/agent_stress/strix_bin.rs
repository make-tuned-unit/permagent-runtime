//! strix sweep scenarios (compiled inside the permagentd bin crate).

use super::{probe_dependencies, sweep_once};
use crate::state::AppState;
use permagent::projects::{self, CreateProject};
use permagent_stress::{scenario, Spec};

/// Isolation + honesty: with no scanner and a dead Docker, the Guard says so
/// ONCE (one ActionRequired briefing), scans nothing, stamps no scan, and never
/// reaches ssh/rsync (so never reaches m1). The scanner and docker binaries are
/// faked through the PERMAGENT_STRIX_BIN / PERMAGENT_DOCKER_BIN seam.
#[test]
fn a_missing_scanner_and_dead_docker_is_one_loud_briefing_and_touches_nothing() {
    scenario!(Spec::new("strix", 10, 180), |sb| async move {
        permagent::config::base::forbid_real_side_effects();
        std::env::set_var("PERMAGENT_STRIX_BIN", sb.work_dir().join("no-such-strix"));
        let fake_docker = sb.work_dir().join("fake-docker");
        std::fs::write(&fake_docker, "#!/bin/sh\nexit 1\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("PERMAGENT_DOCKER_BIN", &fake_docker);
        let state = AppState::new(true).await.unwrap();
        let pool = state.session_manager().pool_clone().await.unwrap();
        permagent::session::spectral_schema::apply_briefings_schema(&pool).await.unwrap();
        let root = sb.work_dir().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        projects::create_project(
            &pool,
            CreateProject {
                name: "Guarded".into(),
                root_path: Some(root.to_string_lossy().to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for _ in 0..2 {
            let r = sweep_once(&state).await;
            assert!(r.is_err() && r.unwrap_err().contains("preflight failed"));
        }
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_briefings WHERE kind='preflight_failed'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1, "said once per condition");
        let status = probe_dependencies().await;
        assert!(!status.dependencies_ready);
        let meta: String = sqlx::query_scalar("SELECT metadata_json FROM projects WHERE name='Guarded'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!meta.contains("strix_last_scan"), "a blocked sweep must not stamp a scan: {meta}");
        assert!(sb.shim_calls().is_empty(), "scanner/ssh/rsync/docker shim reached: {:?}", sb.shim_calls());
    });
}
