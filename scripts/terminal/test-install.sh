#!/bin/bash
# Offline integration tests. Only synthetic archives under a temporary HOME.
set -euo pipefail
unset CDPATH
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
here=$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/permagent-terminal.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
export HOME="$scratch/test home"
archive="$scratch/extracted terminal"
installer="$archive/install.sh"
bin="$HOME/.local/bin"
exe="$bin/permagent"
receipt="$bin/.permagent-terminal.sha256"
log="$scratch/output"
mkdir "$HOME" "$archive"
cp "$here/install.sh" "$installer"
cd "$scratch"

fail() { cat "$log" >&2; printf 'FAIL: %s\n' "$*" >&2; exit 1; }
run_install() { /bin/bash "$installer" "$@" > "$log" 2>&1; }
reject() {
    local message=$1
    shift
    if run_install "$@"; then fail "expected rejection: $message"; fi
    grep -Fq -- "$message" "$log" || fail "missing diagnostic: $message"
}
manifest() {
    (cd "$archive" && shasum -a 256 BUILD.txt README.md LICENSE demo.py usage.py propose.py repair.py repair_local.py repair_line.py sandbox_python.py shipping.py check_shipping.py install.sh permagent > SHA256SUMS)
}
release() {
    cat > "$archive/permagent" <<'FAKE'
#!/bin/bash
[[ $1 == --version && $PERMAGENT_PATH_ROOT == "$HOME" && $PERMAGENT_DISABLE_KEYRING == 1 ]] || exit 17
FAKE
    printf "echo 'permagent %s'\n" "$1" >> "$archive/permagent"
    chmod 755 "$archive/permagent"
    for name in BUILD.txt LICENSE README.md demo.py usage.py propose.py repair.py repair_local.py repair_line.py sandbox_python.py shipping.py check_shipping.py; do
        printf 'fixture %s\n' "$1" > "$archive/$name"
    done
    manifest
}
check_clean() {
    [[ ! -e $1/.permagent-terminal.lock ]] || fail 'staging directory left behind'
}

run_install --help || fail 'help requires the archive'
reject 'needs a path' --bin-dir
reject 'Unknown option' --force
release 1.31.0
if [[ $(uname -sm) != 'Darwin arm64' ]]; then
    reject 'Requires macOS'
    printf 'PASS: unsupported system refused. Run the install tests on macOS arm64.\n'
    exit 0
fi

run_install || fail 'default install'
[[ -x $exe && -f $receipt && ! -L $exe ]] || fail 'missing executable or receipt'
cmp "$exe" "$archive/permagent" || fail 'installed bytes changed'
grep -q '1.31.0' "$log" && grep -q 'demo.py' "$log" && grep -q README.md "$log" || fail 'missing quickstart'
[[ ! -e $HOME/.zshrc && ! -e $HOME/.bash_profile ]] || fail 'modified shell configuration'
run_install || fail 'reinstall'
check_clean "$bin"
cp "$exe" previous
cp "$receipt" previous.receipt
printf 'PASS: isolated install, version check and reinstall\n'

release 1.32.0
printf '\necho tampered\n' >> "$archive/permagent"
reject 'Checksum mismatch'
release 1.32.0
for helper in demo.py usage.py propose.py repair.py repair_local.py repair_line.py sandbox_python.py shipping.py check_shipping.py; do
    printf 'altered' > "$archive/$helper"
    reject 'Checksum mismatch'
    release 1.32.0
done
sed -i '' '/README.md/d' "$archive/SHA256SUMS"
reject 'Checksum mismatch'
manifest
printf 'unexpected file\n' >> "$archive/SHA256SUMS"
reject 'Checksum mismatch'
release 1.32.0
mv "$archive/LICENSE" real-license
ln -s "$scratch/real-license" "$archive/LICENSE"
reject 'linked archive file'
rm "$archive/LICENSE"
release 1.32.0
printf 'exit 1\n' >> "$archive/permagent"
manifest
reject 'failed its version check'
release invalid
reject 'Unexpected executable version'
cmp "$exe" previous && cmp "$receipt" previous.receipt || fail 'broken upgrade changed installed files'
check_clean "$bin"
printf 'PASS: tamper, partial and extra manifests, linked payload, failed version check\n'

release 1.32.0
run_install || fail 'upgrade'
cmp "$exe" "$archive/permagent" || fail 'upgrade missing'
printf 'owner change\n' >> "$exe"
reject 'changed'
reject 'changed' --uninstall
grep -q 'owner change' "$exe" || fail 'modified executable lost'
cp "$archive/permagent" "$exe"
printf 'preserve me\n' > "$bin/another-command"
run_install --uninstall || fail 'uninstall'
[[ ! -e $exe && ! -e $receipt && -f $bin/another-command ]] || fail 'unexpected uninstall contents'
run_install --uninstall || fail 'repeat uninstall'
check_clean "$bin"
printf 'PASS: upgrade, edited executable protection, clean uninstall\n'

printf 'desktop launcher\n' > desktop
cp desktop "$exe"
chmod 755 "$exe"
reject 'Unmanaged'
reject 'Unmanaged' --uninstall
cmp "$exe" desktop || fail 'foreign launcher changed'
rm "$exe"
for destination in "$scratch/desktop" "$scratch/absent"; do
    ln -s "$destination" "$exe"
    reject 'symlink'
    reject 'symlink' --uninstall
    [[ -L $exe && $(readlink "$exe") == "$destination" ]] || fail 'symlink changed'
    rm "$exe"
done
ln -s "$scratch/desktop" "$receipt"
reject 'symlink'
[[ -L $receipt && ! -e $exe && $(cat desktop) == 'desktop launcher' ]] || fail 'linked receipt followed'
rm "$receipt"
mkdir "$bin/.permagent-terminal.lock"
reject 'Cannot reserve'
rmdir "$bin/.permagent-terminal.lock"
printf 'PASS: foreign launcher, desktop symlinks, receipt symlink and concurrent install protection\n'

# Simulate the desktop taking over our launcher during a slow version check.
run_install || fail 'install before desktop update'
cat >> "$archive/permagent" <<'UPDATE'
[[ $PWD == */permagent-terminal.*/test\ home/.local/bin/.permagent-terminal.lock ]] || exit 18
[[ $(cat ../another-command) == 'preserve me' ]] || exit 19
rm ../permagent
ln -s another-command ../permagent
UPDATE
manifest
reject 'symlink'
[[ -L $exe && $(cat "$exe") == 'preserve me' ]] || fail 'desktop update overwritten'
release 1.32.0
printf 'PASS: concurrent desktop launcher replacement\n'

custom='my tools/terminal bin'
run_install --bin-dir "$custom" || fail 'custom directory with spaces'
cmp "$custom/permagent" "$archive/permagent" || fail 'wrong custom destination'
mv "$archive/SHA256SUMS" saved-manifest
run_install --uninstall --bin-dir "$custom" || fail 'uninstall required original archive'
[[ ! -e $custom/permagent && ! -e $custom/.permagent-terminal.sha256 ]] || fail 'custom uninstall'
check_clean "$custom"
printf 'PASS: custom path with spaces and standalone uninstall\n'
