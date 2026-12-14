#!/usr/bin/env python3
"""Verify the application a customer installs from each signed distribution."""
from contextlib import contextmanager
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from verify_bundle_pairing import verify as verify_browser_pairing


def app_hash(app):
    if app.is_symlink() or not app.is_dir():
        raise ValueError(f"Expected a bundled app at {app}")
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", str(app)],
                   check=True)
    details = subprocess.run(
        ["/usr/bin/codesign", "-d", "--arch", "arm64", "--verbose=4", str(app)],
        stderr=subprocess.PIPE, text=True, check=True,
    ).stderr
    match = re.search(r"^CDHash=([0-9a-f]{40})$", details, re.MULTILINE)
    if not match:
        raise ValueError(f"Could not identify the signed Apple Silicon payload at {app}")
    return match.group(1)


@contextmanager
def mounted_image(image):
    path = Path(tempfile.mkdtemp(prefix="permagent-release-dmg-"))
    try:
        subprocess.run(["/usr/bin/hdiutil", "attach", "-readonly", "-nobrowse",
                        "-noautoopen", "-mountpoint", str(path), str(image)], check=True)
        try:
            yield path
        finally:
            subprocess.run(["/usr/bin/hdiutil", "detach", str(path)], check=True)
    finally:
        # Only remove an empty mountpoint. A detach failure must remain visible.
        if path.exists() and not path.is_mount():
            path.rmdir()


def require_same_app(expected, app):
    if app_hash(app) != expected:
        raise ValueError(f"Signed application differs from the release candidate at {app}")


def main(app, image, archive):
    expected = app_hash(app)
    with mounted_image(image) as mounted:
        installed = mounted / app.name
        require_same_app(expected, installed)
        verify_browser_pairing(installed)
    with tempfile.TemporaryDirectory(prefix="permagent-release-updater-") as directory:
        subprocess.run(["/usr/bin/tar", "-xpf", str(archive), "-C", directory], check=True)
        upgraded = Path(directory) / app.name
        require_same_app(expected, upgraded)
        subprocess.run([str(upgraded / "Contents/Resources/permagent-audiocap"), "--self-test"],
                       check=True)
    print("DMG and updater contain the verified app. Installed pairing and recorder passed.")


if __name__ == "__main__":
    main(*(Path(arg).resolve() for arg in sys.argv[1:]))
