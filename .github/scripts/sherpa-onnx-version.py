"""Print the native release matching the locked Sherpa binding and FFI crate."""
import argparse
import ctypes
from pathlib import Path
import tomllib

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--library", type=Path, help="Verify the staged native C API library")
options = parser.parse_args()
lockfile = Path(__file__).resolve().parents[2] / "Cargo.lock"
with lockfile.open("rb") as lock:
    packages = tomllib.load(lock)["package"]
names = {"sherpa-onnx", "sherpa-onnx-sys"}
bindings = [package for package in packages if package["name"] in names]
versions = {package["version"] for package in bindings}
if len(bindings) != 2 or {p["name"] for p in bindings} != names or len(versions) != 1:
    raise SystemExit("Expected one matching sherpa-onnx / sherpa-onnx-sys version in Cargo.lock")
version = versions.pop()
if options.library is not None:
    library = ctypes.CDLL(str(options.library.resolve(strict=True)))
    get_version = library.SherpaOnnxGetVersionStr
    get_version.argtypes = []
    get_version.restype = ctypes.c_char_p
    native_version = get_version().decode("ascii")
    if native_version != version:
        raise SystemExit(f"Expected native Sherpa {version}, found {native_version}")
print(version)
