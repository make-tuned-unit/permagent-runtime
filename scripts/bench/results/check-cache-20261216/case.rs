use checkbench::{clear_goal, content_fingerprint, get_or_run, CachedCheckResult};
use std::{
    fs,
    path::Path,
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

fn git(root: &Path, args: &[&str]) {
    assert!(Command::new("git")
        .current_dir(root)
        .args(args)
        .status()
        .unwrap()
        .success());
}

#[tokio::main(worker_threads = 4)]
async fn main() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let pkg = root.join("src/package");
    fs::create_dir_all(&pkg).unwrap();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "fixture@example.invalid"]);
    for i in 0..50 {
        fs::write(
            pkg.join(format!("mod_{i}.rs")),
            format!("pub fn value_{i}() -> i32 {{ {i} }}\n"),
        )
        .unwrap();
    }
    git(root, &["add", "."]);
    git(root, &["commit", "--no-gpg-sign", "-qm", "init"]);
    let fixture = root.join("fixture.txt");
    fs::write(&fixture, b"outside").unwrap();
    for case in ["clean", "dirty"] {
        if case == "dirty" {
            fs::write(pkg.join("mod_1.rs"), "pub fn value_1() -> i32 { -1 }").unwrap();
        }
        for (name, path) in [("root", root), ("nested", &pkg)] {
            let t = Instant::now();
            let mut valid = 0;
            for _ in 0..30 {
                valid += usize::from(content_fingerprint(path).await.is_some());
            }
            println!(
                "{case} {name} snapshots {valid}/30 avg_ms {:.2}",
                t.elapsed().as_secs_f64() * 1000. / 30.
            );
        }
    }
    let script = root.join("verify.py");
    fs::write(
        &script,
        concat!(
            "from pathlib import Path\n",
            "import sys, time\n",
            "assert Path(sys.argv[1]).read_text() == 'outside'\n",
            "time.sleep(.20)\n",
        ),
    )
    .unwrap();
    for (name, path, n, parallel) in [
        ("nested", pkg.as_path(), 6, false),
        ("concurrent", root, 8, true),
        ("root", root, 6, false),
    ] {
        for trial in 0..3 {
            let counter = Arc::new(AtomicUsize::new(0));
            let started = Instant::now();
            let mut tasks = vec![];
            for _ in 0..n {
                let counter = counter.clone();
                let dir = path.to_owned();
                let script = script.clone();
                let fixture = fixture.clone();
                let handle = tokio::spawn(async move {
                    let (verdict, _) =
                        get_or_run(name, "python3 -B verify.py fixture.txt", &dir, || async {
                            counter.fetch_add(1, Ordering::SeqCst);
                            let status = tokio::process::Command::new("python3")
                                .arg("-B")
                                .arg(script)
                                .arg(fixture)
                                .current_dir(&dir)
                                .status()
                                .await
                                .unwrap();
                            CachedCheckResult {
                                passed: status.success(),
                            }
                        })
                        .await;
                    assert!(verdict.passed);
                });
                if parallel {
                    tasks.push(handle);
                } else {
                    handle.await.unwrap();
                }
            }
            for task in tasks {
                tokio::time::timeout(Duration::from_secs(10), task)
                    .await
                    .unwrap()
                    .unwrap();
            }
            println!(
                "{name} trial {trial} executed {}/{n} {:.1} ms",
                counter.load(Ordering::SeqCst),
                started.elapsed().as_secs_f64() * 1000.
            );
            clear_goal(name);
        }
    }
}
