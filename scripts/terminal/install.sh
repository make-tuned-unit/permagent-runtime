#!/bin/bash
# Install from an extracted, externally verified Permagent Terminal archive.
# Stock macOS Bash 3.2. Only the executable and its ownership receipt persist.
set -euo pipefail
umask 077
original_path=${PATH:-}
export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
unset CDPATH

fail() { printf 'Permagent: %s\n' "$*" >&2; exit 1; }
usage() {
    cat <<'HELP'
Permagent Terminal for macOS on Apple silicon

  ./install.sh [--bin-dir PATH]              Install or upgrade
  ./install.sh [--bin-dir PATH] --uninstall  Remove this managed installation
  ./install.sh --help                        Show this help

The default directory is $HOME/.local/bin. No sudo or shell edits are needed.
Keep .permagent-terminal.sha256 beside the executable for upgrades and removal.
Uninstall leaves your configuration, credentials and projects alone.
HELP
}

uninstall=false
bin_dir=
while (( $# )); do
    case "$1" in
        --bin-dir)
            [[ $# -ge 2 && -n ${2:-} && $2 != --* ]] || fail '--bin-dir needs a path'
            bin_dir=$2
            shift 2 ;;
        --uninstall) uninstall=true; shift ;;
        -h|--help) usage; exit 0 ;;
        *) fail "Unknown option $1. Run ./install.sh --help." ;;
    esac
done

[[ $EUID -ne 0 ]] || fail 'Run as your own user, without sudo.'
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] ||
    fail 'Requires macOS on Apple silicon. Use a native arm64 terminal.'
if [[ -z $bin_dir ]]; then
    [[ ${HOME:-} == /* ]] || fail 'Set HOME or specify --bin-dir PATH.'
    bin_dir=$HOME/.local/bin
fi
[[ $bin_dir == /* ]] || bin_dir=$PWD/$bin_dir
while [[ $bin_dir == */ && $bin_dir != / ]]; do bin_dir=${bin_dir%/}; done
[[ ! -L $bin_dir ]] || fail "Choose a directory instead of a symlink: $bin_dir"

if [[ $uninstall == false ]]; then
    archive=$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
    files=(permagent install.sh README.md LICENSE BUILD.txt demo.py usage.py propose.py repair.py repair_local.py repair_line.py sandbox_python.py shipping.py check_shipping.py)
    for name in SHA256SUMS "${files[@]}"; do
        [[ -f $archive/$name && ! -L $archive/$name ]] ||
            fail "Missing or linked archive file: $name"
    done
    # Hash a fixed allowlist. Never interpret filenames from an untrusted manifest.
    sums=$(cd "$archive" && shasum -a 256 "${files[@]}" | sort)
    manifest=$(sort "$archive/SHA256SUMS")
    [[ $sums == "$manifest" ]] || fail 'Checksum mismatch. Extract a fresh verified archive.'
    expected=$(printf '%s\n' "$sums" | awk '$2 == "permagent" {print $1}')
    mkdir -p "$bin_dir" || fail "Cannot create $bin_dir. Choose a writable --bin-dir."
elif [[ ! -e $bin_dir ]]; then
    printf 'No managed installation in %s.\n' "$bin_dir"
    exit 0
fi

bin_dir=$(cd -P -- "$bin_dir" && pwd -P) || fail 'Cannot open the installation directory.'
target=$bin_dir/permagent
receipt=$bin_dir/.permagent-terminal.sha256
# Serialize upgrades and keep all renames on the destination filesystem.
work=$bin_dir/.permagent-terminal.lock
mkdir "$work" 2>/dev/null || fail "Cannot reserve $work. Check permissions or another installation."
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

fingerprint() {
    local sum
    sum=$(shasum -a 256 < "$1") || return 1
    printf '%s\n' "${sum%% *}"
}

# Validate again immediately before publishing an upgrade. A desktop updater
# can replace the launcher while the new build is running its version check.
check_files() {
    [[ ! -L $target && ! -L $receipt ]] ||
        fail "A symlink already exists in $bin_dir. Keep it and choose another --bin-dir."
    [[ -f $target && -O $target && -f $receipt && -O $receipt ]] ||
        fail "Unmanaged installation in $bin_dir. Choose another --bin-dir."
}
verify_owner() {
    local current
    check_files
    current=$(fingerprint "$target")
    [[ $(cat "$receipt") == "permagent-terminal-v1 $current" ]] ||
        fail "File or receipt changed in $bin_dir. Leaving both untouched."
}
managed=false
if [[ -e $target || -L $target || -e $receipt || -L $receipt ]]; then
    check_files
    managed=true
fi

if [[ $uninstall == true ]]; then
    if [[ $managed == true ]]; then
        verify_owner
        rm "$target" "$receipt"
        printf 'Removed %s. Your configuration and projects were preserved.\n' "$target"
    else
        printf 'No managed installation in %s.\n' "$bin_dir"
    fi
    exit 0
fi

cp "$archive/permagent" "$work/permagent"
chmod 755 "$work/permagent"
[[ $(fingerprint "$work/permagent") == "$expected" ]] || fail 'Staged executable failed verification.'
mkdir "$work/home"
version=$(cd "$work" && env -i PATH="$PATH" HOME="$work/home" TMPDIR="$work" \
    PERMAGENT_PATH_ROOT="$work/home" PERMAGENT_DISABLE_KEYRING=1 ./permagent --version) ||
    fail 'The verified executable failed its version check. Existing installation preserved.'
[[ $version =~ ^permagent[[:blank:]][0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$ ]] ||
    fail 'Unexpected executable version. Existing installation preserved.'
printf 'permagent-terminal-v1 %s\n' "$expected" > "$work/receipt"

if [[ $managed == true ]]; then
    verify_owner
    ln "$target" "$work/previous"
    mv -fh "$work/permagent" "$target"
    if ! mv -fh "$work/receipt" "$receipt"; then
        mv -fh "$work/previous" "$target"
        fail 'Could not update the receipt. Restored the previous executable.'
    fi
else
    # Hard links publish new files without overwriting an existing name.
    ln -h "$work/permagent" "$target"
    if ! ln -h "$work/receipt" "$receipt"; then
        [[ $target -ef $work/permagent ]] && rm "$target"
        fail 'Could not create the installation receipt.'
    fi
fi

printf '\nInstalled Permagent Terminal %s\n  %s\n' "${version#permagent }" "$target"
if [[ $(PATH=$original_path command -v permagent || true) != "$target" ]]; then
    printf 'To use this copy in your current shell, run\n  export PATH=%q:"$PATH"\n' "$bin_dir"
fi
printf 'Preview a coding session offline\n  %q code --dry-run\n' "$target"
printf 'See README.md for the quickstart and demo.py for a walkthrough in the extracted folder.\n'
