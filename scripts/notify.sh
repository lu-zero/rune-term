#!/usr/bin/env bash
# Headless snapshot of OSC 9 and OSC 777 notifications.
# Set IN_APP=false or SYSTEM=false to turn either surface off, and SNAP to
# choose where the PNG lands. Both default to on and to $TMPDIR.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/rune-term"

cat > "$tmp/rune-term/config.toml" <<EOF
version = 1
[settings]
in_app_notifications = ${IN_APP:-true}
system_notifications = ${SYSTEM:-true}
EOF

printf '\033]9;Build done\007\033]777;notify;Build;all tests passed\007' > "$tmp/inject"

cargo build --manifest-path "$root/Cargo.toml" -p rune-term
out="${SNAP:-${TMPDIR:-/tmp}/rune-term-notify.png}"
XDG_CONFIG_HOME="$tmp" RUNE_TERM_INJECT="$tmp/inject" \
    "$root/target/debug/rune-term" --rune-args \
    --snap "$out" --frames 5 --size 800x500 --scale 1

echo "snapshot: $out"
