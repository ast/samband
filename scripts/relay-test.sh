#!/usr/bin/env bash
# Start a relay on loopback and place a call through it.
#
#   scripts/relay-test.sh [speech.wav] [profile]
#
# Needs the dev shell and a release build: cargo build --release.
set -euo pipefail
export LC_ALL=C

dir="$(dirname "$0")/../target/release"
[ -x "$dir/samband" ] && [ -x "$dir/sambandd" ] || { echo "build first: cargo build --release" >&2; exit 1; }
work="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$work"' EXIT

input="${1:-}"
profile="${2:-p1}"
if [ -z "$input" ]; then
  espeak-ng -w "$work/raw.wav" "This call is going through a relay. One two three four five."
  sox "$work/raw.wav" -r 48000 -c 1 -b 16 "$work/speech.wav" 2>/dev/null
  input="$work/speech.wav"
fi

a="$("$dir/samband" keygen "$work/a.key")"
b="$("$dir/samband" keygen "$work/b.key")"
relay="$("$dir/sambandd" keygen "$work/relay.key")"
printf '%s\n%s\n' "$a" "$b" >"$work/allow"

"$dir/sambandd" run --key "$work/relay.key" --bind 127.0.0.1:47919 --allow "$work/allow" --verbose \
    >"$work/relay.log" 2>&1 &
sleep 0.3
"$dir/samband" listen --key "$work/b.key" --peer "$a" --relay 127.0.0.1:47919 --relay-key "$relay" \
    --out "$work/out.wav" >"$work/listen.log" 2>&1 &
listener=$!
sleep 0.5
"$dir/samband" call --key "$work/a.key" --peer "$b" --relay 127.0.0.1:47919 --relay-key "$relay" \
    --profile "$profile" --in "$input" 2>&1 | grep -v '^\[' | sed 's/^/caller:   /'
wait "$listener" || true

grep -v '^\[' "$work/listen.log" | sed 's/^/listener: /'
grep '^\[' "$work/listen.log" | tail -2 | sed 's/^/listener: /'
sed 's/^/relay:    /' "$work/relay.log"
echo "received $(soxi -D "$work/out.wav") s of audio, sent $(soxi -D "$input") s"
