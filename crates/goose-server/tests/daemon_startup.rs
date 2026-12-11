use std::net::TcpListener;
use std::time::Duration;

#[tokio::test]
async fn occupied_port_is_rejected_before_profile_initialization() {
    let occupied = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = occupied.local_addr().unwrap();
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let mut daemon = tokio::process::Command::new(env!("CARGO_BIN_EXE_permagentd"));
    daemon
        .args([
            "agent",
            "--host",
            "127.0.0.1",
            "--port",
            &addr.port().to_string(),
        ])
        .env("HOME", root.path())
        .env("PERMAGENT_PATH_ROOT", &profile)
        .env("PERMAGENT_CONFIG", profile.join("config.yaml"))
        .env("PERMAGENT_DISABLE_KEYRING", "1")
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(10), daemon.output())
        .await
        .expect("daemon waited on startup with an occupied port")
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("failed to bind daemon at {addr}")),
        "{stderr}"
    );
    assert!(
        !profile.exists(),
        "the losing daemon initialized its profile"
    );
}
