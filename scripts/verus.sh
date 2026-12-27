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
# - A mark of a trusted function, `verus::trusted` or
#   `verifier::external_body`, stands directly under `// TRUSTED: <why>`, too:
#   a proven function may call a function that Verus does not read only if
#   that one carries both.
# - In a module proved whole, each `fn` outside the proof files and the
#   `#[cfg(test)]` modules has, in the attributes and comments directly above
#   it, a contract, `// MODEL: <Model>.<Action>` or `// TRUSTED: <why>`. No
#   `cfg` stands there with a contract: Verus might not read that function.
# - A model marker names a definition of a model whose traces are replayed.
whole=(src/cpus)
gate() {
    local at marker model action tla
    : >"$models"
    awk -v whole="${whole[*]}" '
    function bad(why) { printf "%s:%d: %s\n", FILENAME, FNR, why; failed = 1 }
    BEGIN { nwhole = split(whole, dirs, " ") }
    FNR == 1 {
        reason = gate = class = cfg = tests = test_next = 0
        proof = FILENAME ~ /\/proof(\.rs$|\/)/
        module = ""
        for (i = 1; i <= nwhole; i++) if (index(FILENAME, dirs[i] "/") == 1) module = dirs[i]
    }
    /\/\*|\*\// { bad("no block comments: this check reads single lines") }
    /^ *\/\// {
        if (/^ *\/\/ TRUSTED: *[^ ]/) { reason = 1; class = "trusted" }
        if (/^ *\/\/ MODEL: [A-Za-z0-9]+\.[A-Z][A-Za-z0-9_]*$/) {
            if (!class) class = "model"
            print FILENAME ":" FNR, $3 >models
        } else if (/^ *\/\/ MODEL:/) bad("a model marker is `// MODEL: <Model>.<Action>`")
        next
    }
    !proof {
        lemma = gate && /^ +vstd::prelude::proof!\(proof::[a-z_]+\([a-z_, ]*\)\);$/
        if (gate && !lemma && !/^mod proof;$/)
            bad("only `mod proof;` and a call of a lemma may depend on the feature `verify`")
        if (!gate && /^mod proof;$/) bad("`mod proof;` belongs behind the feature `verify`")
        gate = /^ *#\[cfg\(feature = "verify"\)\]$/
        marker = /^ *#\[cfg_attr\(feature = "verify", vstd::prelude::verus_verify\)\]$/
        mark = /^ *#\[cfg_attr\(feature = "verify", (verus::trusted|verifier::external_body)\)\]$/
        if (mark && !reason) bad("the mark of a trusted function without `// TRUSTED: <why>` directly above")
        # Without its balanced parentheses, a contract alone leaves `)]`. One
        # in a string would break the count, so a contract has no quotes.
        rest = $0
        if (sub(/^ *#\[cfg_attr\((feature = "verify"|verus_only), vstd::prelude::verus_spec/, "", rest) && rest !~ /["\047]/)
            while (gsub(/\([^()]*\)/, "", rest)) continue
        if (rest == ")]" && /feature = "verify"/ && !class) class = "contracts"
        if (rest != ")]" && !gate && !lemma && !marker && !mark && /"verify"|verus|vstd|pdd_refute/)
            bad("Verus belongs in a proof file; here only a contract, a marker or a call of a lemma may name it")
        if (test_next && /^mod [a-z_]+ \{$/) tests = 1
        if (/^\}$/) tests = 0
        if (/^ *#\[cfg\(/ && !gate) cfg = 1
        test_next = /^#\[cfg\(test\)\]$/
        if (module != "" && !tests && match($0, /(^|[^A-Za-z0-9_])fn +[A-Za-z0-9_#$]+/)) {
            name = substr($0, RSTART, RLENGTH)
            sub(/^.*fn +/, "", name)
            if (!class) bad("`" name "` has no contract, no `// MODEL: <Model>.<Action>` and no `// TRUSTED: <why>` directly above")
            else if (class == "contracts" && cfg) bad("`" name "` has a contract and a `cfg`: Verus might not read it")
            else count[module, class]++
        }
        if (!/^ *#\[.*\]$/) reason = class = cfg = 0
        next
    }
    /(^|[^a-z_])(assume|admit)([^a-z_]|$)/ { bad("prove it: `assume` and `admit` are refused") }
    /trusted|external|assume_|axiom|no_decreases/ && !reason { bad("an assumption without `// TRUSTED: <why>` directly above") }
    !/^ *#\[.*\]$/ { reason = 0 }
    END {
        for (i = 1; i <= nwhole; i++) {
            contracts = count[dirs[i], "contracts"]; model = count[dirs[i], "model"]; trusted = count[dirs[i], "trusted"]
            printf "%s: %d contracts, %d model, %d trusted\n", dirs[i], contracts, model, trusted
            if (!(contracts + model + trusted)) { print dirs[i] ": no function found"; failed = 1 }
        }
        exit failed
    }
    ' models="$models" "$@" || return 1
    while read -r at marker; do
        model=${marker%.*} action=${marker#*.}
        tla=$(find src -path "*/$model.model/$model.tla")
        if [ -z "$tla" ] || ! { [ -e "${tla%/*}/replay" ] || [ -e "${tla%/*}/trace" ]; }; then
            echo "$at: no model $model with a trace replay"
            return 1
        elif ! grep -Eq "^$action(\(.*\))? *==" "$tla"; then
            echo "$at: $tla does not define $action"
            return 1
        fi
    done <"$models"
}
models=$(mktemp)
log=$(mktemp)
trap 'rm -f "$models" "$log"' EXIT

# The gate checks itself first, on samples of a module proved whole.
sample() {
    local dir rc=0
    dir=$(mktemp -d)
    mkdir -p "$dir"/src/{cpus,Slotq.model/replay,Teardown.model}
    echo 'Submit(t) ==' | tee "$dir/src/Slotq.model/Slotq.tla" >"$dir/src/Teardown.model/Teardown.tla"
    printf '%s\n' "$@" >"$dir/src/cpus/sample.rs"
    (cd "$dir" && whole=(src/cpus) && gate src/cpus/sample.rs) || rc=$?
    rm -r "$dir"
    return "$rc"
}
# usage: refuses <part of the message> <line>..
refuses() {
    local out
    out=$(sample "${@:2}") && die "the trust gate accepts:" "${@:2}"
    [[ $out == *"$1"* ]] || die "the trust gate refuses for another reason than \"$1\":" "$out"
}
contract='#[cfg_attr(feature = "verify", vstd::prelude::verus_spec)]'
trusted='#[cfg_attr(feature = "verify", verus::trusted)]'
body='#[cfg_attr(feature = "verify", verifier::external_body)]'
refuses '`bare` has no contract' 'fn bare() {}'
refuses '`nested` has no contract' "$contract" 'fn outer() {' '    fn nested() {}' '}'
refuses '`far` has no contract' '// TRUSTED: calls the OS.' 'const X: u8 = 0;' 'fn far() {}'
refuses '`empty` has no contract' '// TRUSTED:' 'fn empty() {}'
refuses '`after` has no contract' '#[cfg(test)]' 'mod tests {' '}' 'fn after() {}'
refuses '`$name` has no contract' 'macro_rules! make {' '    fn $name() {}' '}'
refuses '`gated` has a contract and a `cfg`' '#[cfg(feature = "control")]' "$contract" 'fn gated() {}'
refuses 'src/cpus: no function found' 'const X: u8 = 0;'
refuses 'a model marker is' "$contract" '// MODEL: Slotq' 'fn vague() {}'
refuses 'does not define Nope' '// MODEL: Slotq.Nope' 'fn renamed() {}'
refuses 'no model Teardown with a trace replay' '// MODEL: Teardown.Submit' 'fn unreplayed() {}'
for mark in "$trusted" "$body"; do
    refuses 'the mark of a trusted function' "$mark" "$contract" 'fn marked() {}'
    refuses 'the mark of a trusted function' '// TRUSTED: calls the OS.' 'const X: u8 = 0;' "$mark" "$contract" 'fn marked() {}'
done
[ "$(sample '// TRUSTED: calls the OS.' "$trusted" "$body" "$contract" 'fn marked() {}' "$contract" 'fn proven() {}' \
    '// MODEL: Slotq.Submit' 'fn modelled() {}' '#[cfg(test)]' 'mod tests {' '    fn helper() {}' '}')" = \
    'src/cpus: 1 contracts, 1 model, 1 trusted' ] || die "the trust gate miscounts its sample"

mapfile -t sources < <(find src -name '*.rs' | sort)
gate "${sources[@]}" || die "the trust gate failed"

# A target directory of its own, and cleaned: cargo prints no result for a
# crate that it checked before. `cargo verus focus` writes to `verus-partial`.
export CARGO_TARGET_DIR=target/verus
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
