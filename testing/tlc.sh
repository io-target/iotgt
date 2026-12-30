#!/usr/bin/env bash
# Check the TLA+ models beside the code (src/*/*.model and
# iotgt-io/src/*.model) with TLC.
# Needs java, cargo and io_uring, and curl for the first run.
#
# Every <X>.cfg of a model must pass on its <Module>Spec.tla. Every
# broken/<Property>.cfg must fail on its <Module>Broken.tla, with that property:
# one that no wrong model violates may check nothing. An <X>.cfg must check that
# property too.
#
# The traces that tests/slotq_trace.rs records from the real slot engine must be
# behaviours of its model, and the wrong trace it writes must not be one.
#
# The tests of iotgt-io/tests/uring_drop_stress.rs record what they see of the reactor. Its
# model must take each recording, and none of them once it is falsified.
#
# A model may EXTEND the modules of another one.
set -euo pipefail
cd "$(dirname "$0")/.."

jar=$PWD/target/tla2tools-1.7.4.jar
if [ ! -f "$jar" ]; then
	mkdir -p target
	curl -fsSL -o "$jar.part" https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
	mv "$jar.part" "$jar"
fi
if ! echo "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88  $jar" | sha256sum -c --quiet; then
	rm "$jar"
	exit 1
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

models=$(printf '%s:' "$PWD"/src/*/*.model "$PWD"/iotgt-io/src/*.model)

# tlc <spec.tla> <cfg>: TLC's exit code, its output in $tmp/out. $lib is where else
# to look for modules.
lib=$models
tlc() {
	(cd "${1%/*}" && java -XX:+UseParallelGC -Djava.io.tmpdir="$tmp" -DTLA-Library="$lib" \
		-cp "$jar" tlc2.TLC -workers 2 -metadir "$tmp/states" -config "${2#"${1%/*}/"}" "${1##*/}") >"$tmp/out" 2>&1
}

fail() {
	cat "$tmp/out"
	echo "FAIL $1"
	exit 1
}

for cfg in {src/*,iotgt-io/src}/*.model/*.cfg; do
	tlc "${cfg%/*}"/*Spec.tla "$cfg" || fail "$cfg"
	grep -q '^Model checking completed. No error has been found.' "$tmp/out" || fail "$cfg"
	echo "ok   $cfg: $(grep 'distinct states found' "$tmp/out" | tail -1)"
done

for cfg in {src/*,iotgt-io/src}/*.model/broken/*.cfg; do
	prop=$(basename "$cfg" .cfg)
	# TLC does not name a temporal property, so it must be the only one.
	[ "$(grep -E '^(INVARIANT|PROPERT)' "$cfg" | cut -d' ' -f2-)" = "$prop" ] || {
		echo "FAIL $cfg: must check $prop, and nothing else"
		exit 1
	}
	grep -qwE "^(INVARIANT|PROPERT).* $prop" "${cfg%/broken/*}"/*.cfg || {
		echo "FAIL $cfg: no .cfg of the real model checks $prop"
		exit 1
	}
	if tlc "${cfg%/broken/*}"/*Broken.tla "$cfg"; then fail "$cfg: $prop holds"; fi
	grep -qE "^Error: ((Invariant|Action property) $prop is|Temporal properties were) violated" "$tmp/out" ||
		fail "$cfg"
	echo "ok   $cfg: violated, as it must be"
done

replay=src/engine/Slotq.model/replay
SLOTQ_TRACES=$tmp cargo test --no-default-features --test slotq_trace >"$tmp/out" 2>&1 ||
	fail "$replay: cargo test"
lib=$models$tmp
tlc "$replay/SlotqReplay.tla" "$replay/Replay.cfg" || fail "$replay"
grep -q '^Model checking completed. No error has been found.' "$tmp/out" || fail "$replay"
echo "ok   $replay: $(grep 'distinct states found' "$tmp/out" | tail -1)"
lib=$models$tmp/wrong
if tlc "$replay/SlotqReplay.tla" "$replay/Replay.cfg"; then fail "$replay: the wrong trace is replayed"; fi
grep -q '^Error: Deadlock reached.' "$tmp/out" || fail "$replay: the wrong trace"
echo "ok   $replay: the wrong trace is refused, as it must be"

IOTGT_TRACE_DIR=$tmp/traces cargo test -p iotgt-io --test uring_drop_stress
model=iotgt-io/src/Reactor.model
for trace in "$tmp"/traces/*/; do
	test=$(basename "$trace")
	lib=$trace
	for cfg in "$model"/trace/*.cfg; do
		tlc "$model/ReactorTrace.tla" "$cfg" || true
		if [ "${cfg##*/}" = Replay.cfg ]; then
			# The model has taken the last event.
			want='^Error: Invariant Unfinished is violated' result=accepted
		else
			want='^Model checking completed. No error has been found.' result=rejected
		fi
		grep -q "$want" "$tmp/out" || {
			cat "$trace/Trace.tla"
			fail "$cfg: $test not $result"
		}
		echo "ok   $cfg: $test $result, as it must be"
	done
done
