"""Install or start the managed Apple Silicon Mesh stage."""
import argparse
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import platform
import shutil
import signal
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from model_pins import EXPECTED_FILE_HASHES, MODEL_ID, MODEL_REVISION


REQUIREMENTS = ("mlx==0.32.5", "mlx-lm==0.32.2", "safetensors==0.8.0", "ml-dtypes==0.5.4")
# Allow room for wheels, their extracted contents, and the pinned 269 MB model.
MIN_FREE_BYTES = 2 * 1024**3
DEFAULT_HOME = Path.home() / "Library/Application Support/Permagent/MeshStage"
RUNNER = Path(__file__).resolve().with_name("runner.py")

RUNTIME_CHECK = """
from importlib.metadata import version
import sys

if sys.version_info[:2] != (3, 12):
    raise RuntimeError("The managed environment requires Python 3.12")

for requirement in sys.argv[1:]:
    name, expected = requirement.split("==")
    actual = version(name)
    if actual != expected:
        raise RuntimeError(f"{name} is {actual}, expected {expected}")

import mlx.core as mx
import mlx.nn
from mlx_lm.models import llama
from mlx_lm.models.base import create_attention_mask
from mlx_lm.models.cache import KVCache, RotatingKVCache
from mlx_lm.utils import load_config
from safetensors import safe_open
import ml_dtypes

if not mx.metal.is_available():
    raise RuntimeError("MLX cannot access Metal on this Mac")
mx.eval(mx.ones((1,), stream=mx.gpu))
"""

DOWNLOAD = """
import sys
from huggingface_hub import hf_hub_download

repo, revision, directory, *files = sys.argv[1:]
for name in files:
    hf_hub_download(repo, name, revision=revision, local_dir=directory, token=False)
"""


class InstallError(Exception):
    """An installation or prerequisite failure."""


def stage_env(version):
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("HF_", "HUGGING_FACE_", "HUGGINGFACE_", "TRANSFORMERS_", "PIP_", "PYTHON"))}
    env.update(
        TMPDIR=str(version / "tmp"),
        XDG_CACHE_HOME=str(version / "cache"),
        HF_HOME=str(version / "cache/huggingface"),
        HF_HUB_DISABLE_IMPLICIT_TOKEN="1",
        HF_HUB_DISABLE_XET="1",
        PIP_CONFIG_FILE=os.devnull,
        PIP_DISABLE_PIP_VERSION_CHECK="1",
    )
    return env


def run_step(label, args, env):
    try:
        subprocess.run(args, env=env, check=True)
    except subprocess.CalledProcessError as exc:
        if exc.returncode == -signal.SIGINT:
            raise KeyboardInterrupt from exc
        raise InstallError(f"{label} failed (exit {exc.returncode}). See the error above.") from exc
    except OSError as exc:
        raise InstallError(f"{label} failed: {exc}") from exc


def python_in(version):
    return version / "venv/bin/python"


def check_runtime(version):
    run_step("Python runtime and Metal check",
             [python_in(version), "-IB", "-c", RUNTIME_CHECK, *REQUIREMENTS], stage_env(version))


def provision(version):
    env = stage_env(version)
    (version / "tmp").mkdir()
    python = python_in(version)
    run_step("Python 3.12 virtual environment creation",
             [sys.executable, "-IB", "-m", "venv", version / "venv"], env)
    run_step("Runtime dependency installation",
             [python, "-IB", "-m", "pip", "install", "--no-input", "--no-cache-dir",
              "--only-binary=:all:", *REQUIREMENTS], env)
    run_step("Pinned model download",
             [python, "-IB", "-c", DOWNLOAD, MODEL_ID, MODEL_REVISION,
              str(version / "model"), *EXPECTED_FILE_HASHES], env)


def verify_model(model):
    for filename, expected in EXPECTED_FILE_HASHES.items():
        try:
            with (model / filename).open("rb") as artifact:
                actual = hashlib.file_digest(artifact, "sha256").hexdigest()
        except OSError as exc:
            raise InstallError(f"Cannot read model artifact {filename}: {exc}") from exc
        if actual != expected:
            raise InstallError(f"Pinned model artifact hash mismatch: {filename}")


def active_version(managed):
    try:
        version = (managed / "current").resolve(strict=True)
    except FileNotFoundError:
        return None
    if version.parent != managed or not version.name.startswith("version-") or not version.is_dir():
        raise InstallError(f"Invalid managed version pointer in {managed}")
    return version


def install(home, *, provision_version=provision, verify=verify_model, probe=check_runtime,
            disk_usage=shutil.disk_usage):
    managed = home.resolve() / "managed"
    managed.mkdir(parents=True, exist_ok=True)
    current = managed / "current"
    with (managed / "install.lock").open("a") as lock:
        print("Waiting for the managed install lock…", flush=True)
        fcntl.flock(lock, fcntl.LOCK_EX)
        previous = active_version(managed)
        if previous is not None:
            try:
                verify(previous / "model")
                probe(previous)
            except InstallError as exc:
                print(f"Existing installation needs repair: {exc}", file=sys.stderr)
            else:
                return previous

        if disk_usage(managed).free < MIN_FREE_BYTES:
            raise InstallError(f"At least 2 GiB of free disk space is required to install in {managed}.")
        # Create the venv at its permanent path. Activation scripts and console
        # entry points embed this path, so only the pointer moves at publish time.
        version = Path(tempfile.mkdtemp(prefix="version-", dir=managed))
        pending = managed / (version.name + ".link")
        try:
            provision_version(version)
            verify(version / "model")
            probe(version)
            pending.symlink_to(version.name, target_is_directory=True)
            pending.replace(current)
        finally:
            pending.unlink(missing_ok=True)
            if not current.is_symlink() or os.readlink(current) != version.name:
                shutil.rmtree(version, ignore_errors=True)
        return version


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--install-dir", type=Path, default=DEFAULT_HOME,
                        help="Installation directory inside your ~/Library")
    actions = parser.add_subparsers(dest="action", required=True)
    actions.add_parser("install", help="Install the pinned runtime and model")
    start = actions.add_parser("start", help="Start the installed runner in this terminal")
    start.add_argument("--role", choices=("rank0", "rank1"), required=True)
    start.add_argument("--app-origin", required=True, help="Exact app origin shown in Command Center")
    args = parser.parse_args()
    try:
        if sys.platform != "darwin" or platform.machine() != "arm64":
            raise InstallError("Use an Apple Silicon Mac with native arm64 Python 3.12.")
        if sys.version_info[:2] != (3, 12):
            raise InstallError("Python 3.12 is required. Run this command with python3.12.")
        home = args.install_dir.expanduser().resolve()
        library = (Path.home() / "Library").resolve()
        managed = home / "managed"
        if library not in home.parents or managed.resolve() != managed:
            raise InstallError("Choose an installation directory inside your ~/Library.")
        if args.action == "install":
            version = install(home)
            print(f"Managed stage ready at {version}. Use the start command to run it.")
        else:
            version = active_version(managed)
            if version is None:
                raise InstallError("No managed stage is installed here. Run the install command first.")
            python = python_in(version)
            os.execve(python, [str(python), "-EsB", str(RUNNER), "--model-dir", str(version / "model"),
                              "--role", args.role, "--app-origin", args.app_origin], stage_env(version))
    except KeyboardInterrupt:
        parser.exit(130, "\nManaged stage interrupted.\n")
    except OSError as exc:
        detail = "Disk space was exhausted" if exc.errno == errno.ENOSPC else "Cannot access the managed stage"
        parser.exit(1, f"{detail}: {exc}\n")
    except InstallError as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
