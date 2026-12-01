#!/usr/bin/env bash
# Run a one-way call over loopback for every profile and summarise the result.
#
#   scripts/loopback-test.sh [speech.wav] [drop-percent]
#
# Without a WAV file a sample is synthesized with espeak-ng. Needs the dev
# shell (direnv allow) and a release build: cargo build --release.
set -euo pipefail
export LC_ALL=C

bin="$(dirname "$0")/../target/release/samband"
[ -x "$bin" ] || { echo "build first: cargo build --release" >&2; exit 1; }
work="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$work"' EXIT

input="${1:-}"
drop="${2:-0}"
if [ -z "$input" ]; then
  espeak-ng -w "$work/raw.wav" "The quick brown fox jumps over the lazy dog. \
Samband is a narrow band encrypted voice link. One two three four five six seven eight nine ten."
  sox "$work/raw.wav" -r 48000 -c 1 -b 16 "$work/speech.wav" 2>/dev/null
  input="$work/speech.wav"
fi

a="$("$bin" keygen "$work/a.key")"
b="$("$bin" keygen "$work/b.key")"
psk="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
out="${OUT_DIR:-$work}"
port=47927

printf '%-4s %9s %9s %7s %8s %8s %9s  %s\n' prof nominal measured loss conceal out-sec out-rms result
for profile in p0 p1 p2 p3 p4 p5; do
  "$bin" listen --key "$work/b.key" --peer "$a" --psk "$psk" --bind "127.0.0.1:$port" \
      --out "$out/out_$profile.wav" >"$work/listen_$profile.log" 2>&1 &
  listener=$!
  sleep 0.3
  "$bin" call "127.0.0.1:$port" --key "$work/a.key" --peer "$b" --psk "$psk" \
      --profile "$profile" --in "$input" --drop "$drop" >"$work/call_$profile.log" 2>&1 || true
  wait "$listener" || true

  nominal="$("$bin" profiles | awk -v p="$profile" '$1 == p { print $(NF-1) }')"
  # Mean of the per-second receive rates while media was flowing.
  measured="$(grep -o 'rx *[0-9.]*k' "$work/listen_$profile.log" | awk '{ v[NR] = $2 + 0; if (v[NR] > max) max = v[NR] }
      END { for (i in v) if (v[i] > max / 2) { s += v[i]; n++ } if (n) printf "%.2f", s / n; else print "-" }')"
  last="$(grep '^\[' "$work/listen_$profile.log" | tail -1)"
  loss="$(grep -o '| loss *[0-9]*%' "$work/listen_$profile.log" | awk '{ s += $3 + 0; n++ } END { if (n) printf "%.0f%%", s / n; else print "-" }')"
  conceal="$(sed -n 's/.*conceal \([0-9]*\).*/\1/p' <<<"$last")"
  secs="$(soxi -D "$out/out_$profile.wav" 2>/dev/null || echo 0)"
  rms="$(sox "$out/out_$profile.wav" -n stat 2>&1 | awk '/RMS +amplitude/ { print $3 }')"
  result=ok
  grep -q 'SECURE' "$work/listen_$profile.log" || result="NO SESSION"
  grep -q 'peer hung up' "$work/listen_$profile.log" || result="${result/ok/NO CLEAN HANGUP}"
  awk -v r="${rms:-0}" 'BEGIN { exit !(r < 0.005) }' && result="${result/ok/SILENT OUTPUT}"
  printf '%-4s %8sk %8sk %7s %8s %8.1f %9s  %s\n' "$profile" "$nominal" "$measured" "$loss" \
      "${conceal:--}" "$secs" "${rms:--}" "$result"
  port=$((port + 1))
done
[ -n "${OUT_DIR:-}" ] && echo "received audio is in $OUT_DIR"
exit 0
