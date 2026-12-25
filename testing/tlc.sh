#!/usr/bin/env bash
# Check the TLA+ models beside the code (src/*/*.model) with TLC.
# Needs java, and curl for the first run.
#
# Every <X>.cfg of a model must pass on its <Module>Spec.tla. Every
# broken/<Property>.cfg must fail on its <Module>Broken.tla, with that property:
# one that no wrong model violates may check nothing. An <X>.cfg must check that
# property too.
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

# tlc <spec.tla> <cfg>: TLC's exit code, its output in $tmp/out.
tlc() {
	(cd "${1%/*}" && java -XX:+UseParallelGC -Djava.io.tmpdir="$tmp" -cp "$jar" tlc2.TLC \
		-workers 2 -metadir "$tmp/states" -config "${2#"${1%/*}/"}" "${1##*/}") >"$tmp/out" 2>&1
}

fail() {
	cat "$tmp/out"
	echo "FAIL $1"
	exit 1
}

for cfg in src/*/*.model/*.cfg; do
	tlc "${cfg%/*}"/*Spec.tla "$cfg" || fail "$cfg"
	grep -q '^Model checking completed. No error has been found.' "$tmp/out" || fail "$cfg"
	echo "ok   $cfg: $(grep 'distinct states found' "$tmp/out" | tail -1)"
done

for cfg in src/*/*.model/broken/*.cfg; do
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
