#!/usr/bin/env bash
# Check the TLA+ models beside the code (src/*/*.model) with TLC.
# Needs java, and curl for the first run.
#
# Every <X>.cfg of a model must pass on its <Module>Spec.tla.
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
