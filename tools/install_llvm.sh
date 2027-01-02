#!/usr/bin/env bash
# Installs the LLVM the release backend loads (crates/llvm) on a CI runner: what its tests and
# the conformance suite's `llvm` runner need, LLVM's library and the `clang` that compiles the
# unwinder's fixtures. The major version is `MAJOR` in crates/llvm/src/ffi.rs.
#
#     tools/install_llvm.sh DIR
#
# On Windows the two files of LLVM's own release go to DIR, which CI caches: the installer is
# unpacked, not run, once its checksum is the one here. On Linux LLVM's apt repository is added
# and its packages installed (LLVM's release for Linux has no shared library): `clang` is in
# /usr/lib/llvm-22, and the library where the system's loader finds it. `MODDIL_LLVM_DIR` then
# names the directory.
set -euo pipefail

MAJOR=22
RELEASE=22.1.8
WIN64_SHA256=16e5709785fef73c854646241c4a92c5cd574318d1b33c63330dd7721903e55c
APT_KEY=6084F3CF814B57C1CF12EFD515CF4D18AF4F7421

dir=${1:?the directory to install to, on Windows}
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
fetch() { curl -sSfL --retry 5 --retry-all-errors -o "$1" "$2"; }

case "$(uname -s)" in
Linux)
    fetch "$temp/key.asc" https://apt.llvm.org/llvm-snapshot.gpg.key
    # The file has the one key, and it is LLVM's.
    keys=$(gpg --homedir "$temp" --show-keys --with-colons "$temp/key.asc" | grep -A1 '^pub:' | grep '^fpr:' | cut -d: -f10)
    if [ "$keys" != "$APT_KEY" ]; then
        echo "apt.llvm.org's key is $keys, not $APT_KEY" >&2
        exit 1
    fi
    sudo install -D -m 644 "$temp/key.asc" /etc/apt/keyrings/llvm.asc
    codename=$(. /etc/os-release && echo "$VERSION_CODENAME")
    echo "deb [signed-by=/etc/apt/keyrings/llvm.asc] https://apt.llvm.org/$codename/ llvm-toolchain-$codename-$MAJOR main" |
        sudo tee /etc/apt/sources.list.d/llvm.list
    sudo apt-get update -qq
    sudo apt-get install -y -qq --no-install-recommends "libllvm$MAJOR" "clang-$MAJOR"
    "/usr/lib/llvm-$MAJOR/bin/clang" --version
    ;;
MINGW* | MSYS*)
    fetch "$temp/llvm.exe" \
        "https://github.com/llvm/llvm-project/releases/download/llvmorg-$RELEASE/LLVM-$RELEASE-win64.exe"
    echo "$WIN64_SHA256 *$temp/llvm.exe" | sha256sum -c -
    PATH="$PATH:/c/Program Files/7-Zip" 7z x -y -bso0 -bsp0 "-o$(cygpath -m "$dir")" \
        "$(cygpath -m "$temp/llvm.exe")" bin/LLVM-C.dll bin/clang.exe
    "$dir/bin/clang.exe" --version
    ;;
*)
    echo "no LLVM is installed for $(uname -s): its objects are not read yet (crates/llvm/src/eh.rs)" >&2
    exit 1
    ;;
esac
