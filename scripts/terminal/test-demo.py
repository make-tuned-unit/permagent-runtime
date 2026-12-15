#!/usr/bin/env python3
"""Exercise the offline demo from a ZIP, independent of the checkout and CWD."""

import argparse
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path, help="Permagent executable to test")
    binary = parser.parse_args().binary.resolve(strict=True)
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        home = root / "home"
        cwd = root / "unrelated directory"
        release = root / "Extracted Release"
        for folder in (home, cwd, release):
            folder.mkdir()

        archive = root / "demo.zip"
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as files:
            files.write(binary, "permagent")
            files.write(Path(__file__).with_name("demo.py"), "demo.py")
        subprocess.run(["/usr/bin/unzip", "-q", archive, "-d", release], check=True)
        archive.unlink()

        env = {"HOME": str(home), "PATH": "/usr/bin:/bin"}
        # Apple's Python caches even standard-library bytecode under HOME.
        demo = [sys.executable, "-B", str(release / "demo.py")]
        subprocess.run(demo, cwd=cwd, env=env, check=True, timeout=150)
        if any(cwd.iterdir()) or any(home.iterdir()):
            raise SystemExit("The demo left files in the caller's directory or home.")

        # A successful process exit alone cannot stand in for a verified edit.
        noop = subprocess.run(
            demo + ["--binary", "/usr/bin/true"], cwd=cwd, env=env,
            capture_output=True, text=True, timeout=90,
        )
        if noop.returncode != 1 or "did not complete the scripted task" not in noop.stderr:
            raise SystemExit(f"Unexpected no-op result: {noop.returncode} {noop.stderr}")
        print("PASS  ZIP replay, untouched caller directories and no-op rejection")


if __name__ == "__main__":
    main()
