#!/bin/bash
# Verify the download on a fresh profile with no inherited API keys or local tooling.
set -euo pipefail
unset CDPATH
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
src=$(cd "$(dirname "$0")" && pwd -P)
base=permagent-macos-arm64
if [[ $# == 2 && $1 == --dev ]]; then
    base=permagent-dev-macos-arm64
    shift
fi
out=$(cd "${1:?Expected directory containing the ZIP and its checksum}" && pwd -P)
scratch=$(mktemp -d /tmp/permagent-terminal.XXXXXXXX)
trap 'rm -rf "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
cd "$out"
shasum -a 256 -c "$base.zip.sha256"
unzip -q "$base.zip" -d "$scratch"
cd "$scratch/$base"
shasum -a 256 -c SHA256SUMS
codesign --verify --strict ./permagent
digest=$(shasum -a 256 < permagent | cut -d' ' -f1)
grep -Fxq "Binary SHA-256: $digest" BUILD.txt
if [[ $base == permagent-dev-macos-arm64 ]]; then
    grep -Fxq "Cargo artifact SHA-256: $digest" BUILD.txt
    grep -Fq 'Local development preview' BUILD.txt
    grep -Fxq 'CLI features: disable-update,rustls-tls' BUILD.txt
fi
home="$scratch/new user"
mkdir "$home"
clean() {
    env -i PATH="$PATH" HOME="$home" TMPDIR="$scratch" PERMAGENT_PATH_ROOT="$home/profile" \
        PERMAGENT_DISABLE_KEYRING=1 NO_COLOR=1 PYTHONDONTWRITEBYTECODE=1 "$@"
}
bin=$home/.local/bin/permagent
clean ./install.sh
cmp permagent "$bin"
clean "$bin" --version
clean "$bin" code --help > "$scratch/help"
grep -q -- '--dry-run' "$scratch/help"
clean "$bin" code --dry-run --provider ollama --model qwen3 'Review the pagination logic' > "$scratch/plan"
grep -Fq 'ollama/qwen3' "$scratch/plan"
grep -Fq 'approve' "$scratch/plan"
(
    cd "$scratch"
    cp "$base/shipping.py" "$base/check_shipping.py" .
    # Do not let the user's checkout supply the supervisor.
    for helper in repair.py repair_local.py repair_line.py propose.py sandbox_python.py; do
        printf 'raise RuntimeError("checkout module imported")\n' > "$helper"
    done
    clean "$bin" repair shipping.py check_shipping.py > proposal.diff
    grep -Fq '+    if subtotal_cents >= 5000:' proposal.diff
    cmp "$base/shipping.py" shipping.py
    cmp "$base/check_shipping.py" check_shipping.py
    if clean "$bin" repair --limit 0 shipping.py check_shipping.py > /dev/null 2>&1; then
        echo 'Invalid edit limit accepted.' >&2
        exit 1
    fi
    # A passing baseline must finish before even looking up the optional model.
    printf 'def answer():\n    return 42\n' > answer.py
    cat > check_answer.py <<'PY'
import unittest
from answer import answer

class AnswerTests(unittest.TestCase):
    def test_answer(self):
        self.assertEqual(answer(), 42)
PY
    shasum -a 256 answer.py check_answer.py > baseline.sha256
    clean "$bin" repair --local-model permagent-never-installed:smoke --limit 1 \
        -- answer.py check_answer.py > passing.diff
    [[ ! -s passing.diff ]] || { echo 'Unexpected diff for passing tests.' >&2; exit 1; }
    shasum -a 256 -c baseline.sha256
)
[[ ! -e "$home/profile" ]] || { echo 'Offline preview created a profile.' >&2; exit 1; }
if clean "$bin" packs set --role edit --provider cursor-agent --model unsupported > "$scratch/pin" 2>&1; then
    echo 'Unenforceable worker pin accepted.' >&2
    exit 1
fi
grep -Fq 'cannot enforce worker permissions' "$scratch/pin"
clean "$bin" packs show --json | grep -Fxq '{}'
if clean "$bin" code 'Explain this file' </dev/null > "$scratch/tty" 2>&1; then
    echo 'Interactive code accepted piped input.' >&2
    exit 1
fi
grep -q -- '--auto' "$scratch/tty"
clean /usr/bin/python3 -IB propose.py --help > /dev/null
clean /usr/bin/python3 -IB repair.py --help > /dev/null
clean /usr/bin/python3 -IB usage.py --help > /dev/null
clean /usr/bin/python3 -IB demo.py --binary "$bin"
clean /usr/bin/python3 -B "$src/test-code.py" --binary "$bin"
clean /usr/bin/python3 -B "$src/test-code.py" --binary "$bin" --fallback
clean ./install.sh --uninstall
[[ ! -e "$bin" && ! -e "$home/.local/bin/.permagent-terminal.sha256" ]]
echo 'Permagent Terminal archive passed.'
