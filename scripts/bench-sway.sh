#!/usr/bin/env bash
# Window-open and overlay latency, and peak memory, in headless sway (nothing shows on the desktop).
#
#   scripts/bench-sway.sh <laqta binary> <label> [WxH] [number of outputs]
#   python3 scripts/bench-analyze.py target/bench/run-<label> [target/bench/run-<other>]
#
# Needs sway, wtype and gnome-keyring-daemon. Each run has its own session (scripts/sway-session.sh)
# under $LAQTA_BENCH_DIR (default target/bench), with one output or that many side by side:
# a cold start, 12 captures to fill history, each window opened 3 times (closed in between),
# settings and history with the main window open, and 3 region overlays (Escape cancels).
# Timings come from the `laqta::perf` trace points.
set -u
BIN=$(realpath "$1"); LABEL=$2; MODE=${3:-3840x2160}; OUTPUTS=${4:-1}
BASE=$(realpath -m "${LAQTA_BENCH_DIR:-target/bench}")
OUT=$BASE/run-$LABEL; rm -rf "$OUT"; mkdir -p "$OUT"
export BIN OUT RUST_LOG=info,laqta::perf=debug

echo "output * bg #336699 solid_color" > "$OUT/sway.conf"
for i in $(seq "$OUTPUTS"); do
  echo "output HEADLESS-$i resolution $MODE position $(((i - 1) * ${MODE%x*})) 0" >> "$OUT/sway.conf"
done

cat > "$OUT/session.sh" <<'EOS'
#!/usr/bin/env bash
set -u
close_all() { swaymsg '[app_id=".*"] kill' >/dev/null 2>&1; sleep 1.5; }
mark() { echo "$(date -u +%Y-%m-%dT%H:%M:%S.%6NZ) $*" >> "$OUT/marks"; }

mark cold
"$BIN" > "$OUT/stdout.log" 2>&1 &
LAQTA=$!
sleep 6; close_all
mark seed
for _ in $(seq 12); do "$BIN" --action print-screen; sleep 0.8; done
sleep 3; close_all
for a in open-main-window open-settings open-history; do
  for i in 1 2 3; do mark "$a $i"; "$BIN" --action "$a" & sleep 3; close_all; done
done
"$BIN" --action open-main-window & sleep 3
for a in open-settings open-history; do mark "$a +main"; "$BIN" --action "$a" & sleep 3; done
close_all
for i in 1 2 3; do mark "region $i"; "$BIN" --action rectangle-region & sleep 3; wtype -k Escape; sleep 1.5; done
# The most memory the app ever used, captures of every output included.
grep VmHWM "/proc/$LAQTA/status" > "$OUT/memory"
"$BIN" --action exit; sleep 2
EOS
chmod +x "$OUT/session.sh"
"$(dirname "$0")/sway-session.sh" "$OUT" "$OUTPUTS" "$OUT/session.sh" > "$OUT/dbus.log" 2>&1
echo "$OUT"
