#!/bin/bash
# Compares the public API of iotgt-io with the listings in iotgt-io/api/.
# Installs nothing: it says what is missing.
# usage: scripts/public-api.sh [--bless]
# `--bless` writes the listings, for a change that is meant.
set -euo pipefail
cd "$(dirname "$0")/.."

# The text of a listing depends on both. Move them together.
TOOL=0.53.0
NIGHTLY=nightly-2025-11-22

case ${1-} in
'' | --bless) ;;
*)
    echo "usage: scripts/public-api.sh [--bless]" >&2
    exit 2
    ;;
esac

die() {
    printf 'scripts/public-api.sh: %s\n' "$@" >&2
    exit 1
}

rustup toolchain list | grep "^$NIGHTLY-" >/dev/null ||
    die "Rust $NIGHTLY is not installed" "run: rustup toolchain install $NIGHTLY --profile minimal"
[[ $(cargo public-api --version 2>&1) == "cargo-public-api $TOOL" ]] ||
    die "cargo-public-api $TOOL is not installed" "run: cargo install cargo-public-api@$TOOL --locked"

failed=0
for name in default unstable; do
    file=iotgt-io/api/$name.txt
    # `default` stands for no feature at all.
    api=$(cargo "+$NIGHTLY" public-api -p iotgt-io -ss --features "${name#default}")
    if [ "${1-}" = --bless ]; then
        echo "$api" >"$file"
    else
        diff -u "$file" - <<<"$api" || failed=1
    fi
done
[ $failed = 0 ] || die "the public API changed; if that is meant: scripts/public-api.sh --bless"
