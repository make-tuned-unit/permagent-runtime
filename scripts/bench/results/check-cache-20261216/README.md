# Verification cache · 16 December 2026

Six sequential requests from a nested package took **556 ms instead of 1,945 ms** on this Apple Silicon Mac. Eight simultaneous requests ran one verifier and had similar elapsed time to the previous eight independent processes.

| Requests per trial | Verifier launches before → after | Median elapsed before → after |
| --- | --- | --- |
| Six in a nested package | 6 → 1 | 1,944.5 → 556.1 ms |
| Eight concurrent at the repository root | 8 → 1 | 377.35 → 372.2 ms |
| Six sequential at the root | 1 → 1 | 631.7 → 597.35 ms |

[Raw trials](trials.csv) cover two batches of three trials per scenario and version, with the order reversed for the second batch. Each trial began with an empty goal cache. The [driver](case.rs) creates 50 tracked Rust files, edits one, and leaves an untracked fixture and verifier in the repository root. The Python command reads the fixture, checks its contents and sleeps for 200 ms. These timings measure verification overhead and reuse on a synthetic workload. They do not measure live model performance or imply that all builds get the same speedup.

Across both batches, Git fingerprints succeeded on **120 of 120** nested probes, up from zero. This includes 60 probes before and 60 after the tracked edit. The original implementation rejected the relative path to the untracked fixture. The new implementation opens repository-relative names from the worktree root and keeps each package's canonical path in the key.

The isolated Rust module passed 24 tests. Running the new functional cases against the old code reproduced both the nested miss and four simultaneous launches. Other cases cover changes during verification, changes before a waiting caller resumes, cancellation, symlink refusal, separate commands and staging.

## Reproduce from the repository root

The following uses the workspace lockfile and cached Cargo crates. It builds only the cache module and driver in a temporary directory. Recorded tools were Rust 1.97.1, Git 2.56.0 and Python 3.15.2. The two recorded source blobs were `35677104139c5a5393066cce2b1510907a2ed74a` and `3937149c0f55dcc9db459cb92b5b9cc97f62bf99`.

```sh
python3 - <<'PY'
from pathlib import Path
import shutil, subprocess, tempfile

case = Path('scripts/bench/results/check-cache-20261216/case.rs')
before = subprocess.check_output(['git', 'cat-file', 'blob', '35677104139c5a5393066cce2b1510907a2ed74a'])
after = Path('crates/goose/src/check_cache.rs').read_bytes()
with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp)
    (work / 'src').mkdir()
    shutil.copyfile('Cargo.lock', work / 'Cargo.lock')
    shutil.copyfile(case, work / 'src/main.rs')
    (work / 'Cargo.toml').write_text('''
[package]
name = "checkbench"
version = "0.1.0"
edition = "2021"
[dependencies]
tempfile = "3"
tracing = "0.1"
rustix = { version = "1", features = ["fs"] }
tokio = { version = "1.49", features = ["full"] }
hex = "0.4.3"
sha2 = "0.11"
[profile.dev]
debug = 0
incremental = false
''')
    for version, source in [('before', before), ('after', after)]:
        (work / 'src/lib.rs').write_bytes(source)
        subprocess.run(['cargo', 'build', '--offline', '-j', '2'], cwd=work, check=True)
        shutil.copy(work / 'target/debug/checkbench', work / version)
    subprocess.run(['cargo', 'test', '--offline', '--locked', '--lib'], cwd=work, check=True)
    for version in ['after', 'before', 'before', 'after']:
        print(version, flush=True)
        subprocess.run([work / version], cwd=work, check=True)
PY
```
