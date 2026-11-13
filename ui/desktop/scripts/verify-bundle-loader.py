#!/usr/bin/env python3
"""Check bundled Mach-O references and run hermetic sidecar loader smokes.

Run after Tauri has produced Permagent.app and before deployment. This script
does not rewrite binaries or change signatures.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def run(argv: list[str], *, timeout: int = 30) -> str:
    result = subprocess.run(
        argv,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=True,
    )
    return result.stdout


def dependencies(binary: Path) -> list[str]:
    lines = run(["otool", "-L", str(binary)]).splitlines()
    if not lines or not lines[0].endswith(":"):
        raise RuntimeError(f"otool -L returned an invalid header for {binary.name}")
    result = []
    for line in lines[1:]:
        match = re.match(r"^\s*(\S+)\s+\(compatibility version ", line)
        if not match:
            raise RuntimeError(f"could not parse a load command in {binary.name}")
        result.append(match.group(1))
    return result


def rpaths(binary: Path) -> list[str]:
    lines = run(["otool", "-l", str(binary)]).splitlines()
    result = []
    for index, line in enumerate(lines):
        if line.strip() != "cmd LC_RPATH":
            continue
        for candidate in lines[index + 1 : index + 5]:
            match = re.match(r"^\s*path\s+(.+?)\s+\(offset \d+\)\s*$", candidate)
            if match:
                result.append(match.group(1))
                break
        else:
            raise RuntimeError(f"could not parse an LC_RPATH entry in {binary.name}")
    return result


def inside(path: Path, root: Path) -> bool:
    try:
        path.resolve(strict=True).relative_to(root.resolve(strict=True))
        return True
    except (OSError, ValueError):
        return False


def is_system_path(path: Path) -> bool:
    text = str(path)
    return text.startswith("/System/Library/") or text.startswith("/usr/lib/")


def expand_relative(reference: str, loader: Path, executable: Path) -> Path:
    if reference.startswith("@loader_path/"):
        return loader.parent / reference[len("@loader_path/") :]
    if reference.startswith("@executable_path/"):
        return executable.parent / reference[len("@executable_path/") :]
    if reference.startswith("/"):
        return Path(reference)
    raise RuntimeError(f"unsupported runpath form: {reference}")


def resolve_dependency(
    dependency: str,
    *,
    loader: Path,
    executable: Path,
    runpath_stack: list[tuple[str, Path]],
) -> Path | None:
    if dependency.startswith("@loader_path/"):
        return expand_relative(dependency, loader, executable)
    if dependency.startswith("@executable_path/"):
        return expand_relative(dependency, loader, executable)
    if dependency.startswith("@rpath/"):
        suffix = dependency[len("@rpath/") :]
        for runpath, owner in reversed(runpath_stack):
            if runpath == "@loader_path":
                base = owner.parent
            elif runpath.startswith("@loader_path/"):
                base = owner.parent / runpath[len("@loader_path/") :]
            elif runpath == "@executable_path":
                base = executable.parent
            elif runpath.startswith("@executable_path/"):
                base = executable.parent / runpath[len("@executable_path/") :]
            elif runpath.startswith("/"):
                base = Path(runpath)
            else:
                raise RuntimeError(f"unsupported LC_RPATH value: {runpath}")
            candidate = base / suffix
            # Recent macOS releases may serve these paths from the dyld shared
            # cache without a corresponding filesystem node.
            if candidate.exists() or is_system_path(candidate):
                return candidate
        return None
    if dependency.startswith("/"):
        path = Path(dependency)
        if is_system_path(path):
            return path
        return path
    raise RuntimeError(f"unsupported Mach-O dependency form: {dependency}")


def validate_closure(
    loader: Path,
    executable: Path,
    bundle_root: Path,
    inherited_runpaths: list[tuple[str, Path]] | None = None,
    seen: set[tuple[Path, Path]] | None = None,
) -> int:
    """Validate one process image and recursively inspect bundled dependencies."""
    if seen is None:
        seen = set()
    key = (loader.resolve(strict=True), executable.resolve(strict=True))
    if key in seen:
        return 0
    seen.add(key)

    stack = list(inherited_runpaths or [])
    own_rpaths = rpaths(loader)
    for value in own_rpaths:
        if value.startswith(("/Users/", "/opt/", "/Volumes/")):
            raise RuntimeError(f"build-host LC_RPATH remains in {loader.name}")
        stack.append((value, loader))

    checked = 0
    for dependency in dependencies(loader):
        if dependency.startswith(("/Users/", "/opt/", "/Volumes/")):
            raise RuntimeError(f"build-host dependency remains in {loader.name}")
        resolved = resolve_dependency(
            dependency,
            loader=loader,
            executable=executable,
            runpath_stack=stack,
        )
        if resolved is None:
            raise RuntimeError(f"unresolved @rpath dependency in {loader.name}: {dependency}")
        if is_system_path(resolved):
            # System dylibs may be supplied from the dyld shared cache and not
            # exist as standalone files. The isolated --version smokes below
            # ask dyld to resolve them on this machine.
            continue
        if not resolved.exists():
            raise RuntimeError(f"unresolved dependency in {loader.name}: {dependency}")
        canonical = resolved.resolve(strict=True)
        if not inside(canonical, bundle_root):
            raise RuntimeError(f"dependency escapes the app bundle in {loader.name}: {dependency}")
        checked += 1
        if canonical.suffix == ".dylib":
            checked += validate_closure(
                canonical,
                executable,
                bundle_root,
                stack,
                seen,
            )
    return checked


def main() -> int:
    if len(sys.argv) > 2:
        raise SystemExit("usage: verify-bundle-loader.py [Permagent.app]")
    script_dir = Path(__file__).resolve().parent
    desktop_dir = script_dir.parent
    repository_root = desktop_dir.parents[1]
    tauri_dir = desktop_dir / "src-tauri"
    requested_app = Path(sys.argv[1]) if len(sys.argv) == 2 else None
    if requested_app is None:
        target_setting = os.environ.get("CARGO_TARGET_DIR")
        if target_setting:
            configured = Path(target_setting)
            target_candidates = (
                [configured] if configured.is_absolute()
                else [repository_root / configured, tauri_dir / configured]
            )
        else:
            target_candidates = [tauri_dir / "target", repository_root / "target"]
        app_candidates = [
            target / "release/bundle/macos/Permagent.app"
            for target in target_candidates
        ]
        existing = list(dict.fromkeys(path for path in app_candidates if path.exists()))
        if len(existing) != 1:
            raise RuntimeError(
                "could not identify one built Permagent.app from the active Cargo target directory"
            )
        requested_app = existing[0]
    if requested_app.is_symlink() or requested_app.name != "Permagent.app":
        raise RuntimeError("expected the built Permagent.app bundle")
    app = requested_app.resolve(strict=True)
    contents = app / "Contents"
    macos = contents / "MacOS"
    frameworks = contents / "Frameworks"
    if not macos.is_dir() or not frameworks.is_dir():
        raise RuntimeError("built app is missing Contents/MacOS or Contents/Frameworks")

    run(["codesign", "--verify", "--deep", "--strict", str(app)], timeout=120)
    executables = [
        macos / "permagent-app",
        macos / "permagentd",
        macos / "permagent",
    ]
    for executable in executables:
        if executable.is_symlink() or not executable.is_file():
            raise RuntimeError(f"expected bundled executable is missing or unsafe: {executable.name}")

    images = executables + sorted(
        path for path in frameworks.rglob("*.dylib")
        if path.is_file() and not path.is_symlink()
    )
    if not any(path.name == "libonnxruntime.dylib" for path in images):
        raise RuntimeError("verified ONNX Runtime dylib is absent from the app bundle")
    if not any(path.name == "libsherpa-onnx-c-api.dylib" for path in images):
        raise RuntimeError("sherpa-onnx dylib is absent from the app bundle")

    resolution_counts = {}
    for executable in executables:
        resolution_counts[executable.name] = validate_closure(executable, executable, app)
    # Validate framework loader-relative references as well. The daemon is the
    # process that loads the bundled speech libraries.
    daemon = macos / "permagentd"
    for library in sorted(path for path in frameworks.rglob("*.dylib") if path.is_file()):
        resolution_counts[library.name] = validate_closure(library, daemon, app)

    with tempfile.TemporaryDirectory(prefix="permagent-loader-smoke-") as temporary:
        private = Path(temporary)
        home = private / "home"
        home.mkdir(mode=0o700)
        env = {
            key: os.environ[key]
            for key in ("USER", "LOGNAME", "LANG", "LC_ALL")
            if key in os.environ
        }
        env.update({
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": str(home),
            "TMPDIR": str(home),
            "PERMAGENT_PATH_ROOT": str(home),
            "PERMAGENT_DISABLE_KEYRING": "1",
        })
        for name in ("permagentd", "permagent"):
            result = subprocess.run(
                [str(macos / name), "--version"],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=20,
                check=True,
                env=env,
            )
            if not result.stdout.strip() and not result.stderr.strip():
                raise RuntimeError(f"{name} --version produced no output")

    print(json.dumps({
        "status": "passed",
        "bundle": str(app),
        "codesign_deep_strict": True,
        "checked_loader_images": resolution_counts,
        "sidecar_version_smokes": ["permagentd", "permagent"],
        "dyld_overrides_inherited": False,
    }, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print(f"bundle loader verification failed: {type(error).__name__}: {error}", file=sys.stderr)
        raise SystemExit(1)
        raise
