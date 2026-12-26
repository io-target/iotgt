#!/bin/bash
# Runs the Verus proofs and the trust gate (docs/architecture.md §11.1).
# Installs nothing: it says what is missing.
# usage: scripts/verus.sh [rdma]
# `rdma` adds the proofs in src/rdma, which need rdma-core to build.
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/verus.env

case ${1-} in
'') features=verify skip=(--exclude-dir=rdma) ;;
rdma) features=verify,rdma skip=() ;;
*)
    echo "usage: scripts/verus.sh [rdma]" >&2
    exit 2
    ;;
esac

die() {
    printf 'scripts/verus.sh: %s\n' "$@" >&2
    exit 1
}

# First: without its Rust, even `verus --version` fails. `list`, because
# `rustup which` installs what is missing.
rustup toolchain list | grep "^$VERUS_RUST-" >/dev/null ||
    die "Rust $VERUS_RUST is not installed" "run: rustup toolchain install $VERUS_RUST --profile minimal"

get="get it from https://github.com/verus-lang/verus/releases/tag/release/$VERUS and put its folder first on the PATH"
command -v verus >/dev/null || die "Verus $VERUS is not on the PATH" "$get"
found=$(verus --version 2>&1) || true
[[ $found == *"Version: $VERUS"* ]] ||
    die "wanted: Verus $VERUS" "found:  $(command -v verus), which says:" "$found" "$get"

# The trust gate, first half: `--no-cheating` below makes Verus refuse
# `assume` and `admit`, and an `external_body`, `assume_specification` or
# axiom that is not marked `#[verus::trusted]`. This half reads the source,
# line by line:
# - Outside the proof files (`proof.rs`), Verus shows only as `mod proof;`,
#   as contracts and loop invariants with no other attribute behind them, as
#   the bare marker `verus_verify`, and as calls of a lemma of the proof file.
#   So neither the feature nor `verus_only`, which only Verus sets, can give
#   Verus another body than the one that ships.
# - In a proof file, `// TRUSTED: <why>` stands directly above each
#   assumption; only comments and attributes may come between.
mapfile -t sources < <(find src -name '*.rs' | sort)
awk '
    function bad(why) { printf "%s:%d: %s\n", FILENAME, FNR, why; failed = 1 }
    FNR == 1 { reason = gate = 0; proof = FILENAME ~ /\/proof(\.rs$|\/)/ }
    /\/\*|\*\// { bad("no block comments: this check reads single lines") }
    /^ *\/\// { if (/^ *\/\/ TRUSTED: *[^ ]/) reason = 1; next }
    !proof {
        lemma = gate && /^ +vstd::prelude::proof!\(proof::[a-z_]+\([a-z_, ]*\)\);$/
        if (gate && !lemma && !/^mod proof;$/)
            bad("only `mod proof;` and a call of a lemma may depend on the feature `verify`")
        if (!gate && /^mod proof;$/) bad("`mod proof;` belongs behind the feature `verify`")
        gate = /^ *#\[cfg\(feature = "verify"\)\]$/
        marker = /^ *#\[cfg_attr\(feature = "verify", vstd::prelude::verus_verify\)\]$/
        # Without its balanced parentheses, a contract alone leaves `)]`. One
        # in a string would break the count, so a contract has no quotes.
        rest = $0
        if (sub(/^ *#\[cfg_attr\((feature = "verify"|verus_only), vstd::prelude::verus_spec/, "", rest) && rest !~ /["\047]/)
            while (gsub(/\([^()]*\)/, "", rest)) continue
        if (rest != ")]" && !gate && !lemma && !marker && /"verify"|verus|vstd|pdd_refute/)
            bad("Verus belongs in a proof file; here only a contract, a marker or a call of a lemma may name it")
        next
    }
    /(^|[^a-z_])(assume|admit)([^a-z_]|$)/ { bad("prove it: `assume` and `admit` are refused") }
    /trusted|external|assume_|axiom|no_decreases/ && !reason { bad("an assumption without `// TRUSTED: <why>` directly above") }
    !/^ *#\[.*\]$/ { reason = 0 }
    END { exit failed }
' "${sources[@]}" || die "the trust gate failed"

# A target directory of its own, and cleaned: cargo prints no result for a
# crate that it checked before. `cargo verus focus` writes to `verus-partial`.
export CARGO_TARGET_DIR=target/verus
log=$(mktemp)
trap 'rm -f "$log"' EXIT
# `focus` is `verify` without the proofs of `vstd`. An attribute on a loop, for
# its invariant, needs `proc_macro_hygiene`; no build reads those attributes.
verify() {
    cargo clean -q -p iotgt --target-dir "$CARGO_TARGET_DIR/verus-partial"
    cargo verus focus --no-default-features --features "$features" -- --no-cheating \
        '-Zcrate-attr=feature(proc_macro_hygiene)' "$@" 2>&1 | tee "$log"
}
result() { grep '^verification results::' "$log" | tail -n 1 || true; }

verify || die "a proof failed"
verified=$(result | sed -n 's/^verification results:: \([1-9][0-9]*\) verified, 0 errors$/\1/p')
[ -n "$verified" ] || die "Verus proved nothing"

# Each proof test has a twin that states a wrong answer. All at once: the
# rest still verifies, and there is one error per twin. Those errors are what
# must happen, so they are shown only if the result is another one.
twins=$(grep -rhF "${skip[@]}" '#[cfg(pdd_refute)]' src | wc -l) || die "no proof test has a twin"
echo "now the $twins twins, wrong on purpose, that Verus must reject"
verify --cfg pdd_refute >/dev/null || true
[ "$(result)" = "verification results:: $verified verified, $twins errors" ] || {
    cat "$log" >&2
    die "wanted: $verified verified, $twins errors" "found:  $(result)"
}
echo "scripts/verus.sh: passed: $verified verified, $twins twins rejected"
