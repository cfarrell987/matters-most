#!/bin/bash
# Benchmark matters-most against the official desktop app with identical input (see docs/dev/testing.md, "Baseline").
# Paths are for the dev machine; needs xdotool, ImageMagick and the isolated baseline in ~/dev/mm-baseline.
# Same scenarios, same input, for matters-most ("ours") and the official desktop app ("official").
# Usage: bench.sh ours|official
set -u
WHO=$1
S=${BENCH_DIR:-/tmp/mm-bench}; mkdir -p "$S"
OUT=$S/bench-$WHO.txt
: > $OUT

pids() {
  if [ "$WHO" = ours ]; then pgrep -x mm-desktop
  else pgrep -f '/home/caleb/dev/mm-baseline/desktop/node_modules/electron/dist/electron'; fi
}
mem() { # total PSS and RSS (kB) across the process tree
  local pss=0 rss=0 p a b
  for p in $(pids); do
    a=$(awk '/^Pss:/{print $2}' /proc/$p/smaps_rollup 2>/dev/null || echo 0)
    b=$(awk '/^Rss:/{print $2}' /proc/$p/smaps_rollup 2>/dev/null || echo 0)
    pss=$((pss + ${a:-0})); rss=$((rss + ${b:-0}))
  done
  echo "$pss $rss"
}
cpu() { # total utime+stime ticks across the tree
  local t=0 p v
  for p in $(pids); do v=$(awk '{print $14+$15}' /proc/$p/stat 2>/dev/null || echo 0); t=$((t + ${v:-0})); done
  echo $t
}
win() {
  if [ "$WHO" = ours ]; then xdotool search --pid "$(pgrep -x mm-desktop)" | tail -1
  else for w in $(xdotool search --onlyvisible --name 'Mattermost' 2>/dev/null); do
      p=$(xdotool getwindowpid $w 2>/dev/null); [ -n "$p" ] && tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null | grep -q mm-baseline && echo $w; done | tail -1; fi
}
launch() {
  if [ "$WHO" = ours ]; then (cd /home/caleb/dev/matters-most && setsid ./target/release/mm-desktop > $S/bench-ours.log 2>&1 < /dev/null &)
  else setsid /home/caleb/dev/mm-baseline/run-baseline.sh > $S/bench-official.log 2>&1 < /dev/null & fi
}
kill_all() {
  # Official: quit the main (non --type=) process gracefully first so cookies/session are flushed.
  local p
  for p in $(pids); do tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null | grep -q -- '--type=' || kill $p 2>/dev/null; done
  for i in $(seq 1 20); do [ -z "$(pids)" ] && break; sleep 0.5; done
  for p in $(pids); do kill -9 $p 2>/dev/null; done; sleep 1; }

# Window-relative coordinates
if [ "$WHO" = ours ]; then
  # Collapsed reply mode: the Threads entry sits above Favorites.
  OFF="150 82"; TOWN="150 142"; IMG="150 175"; SCROLL="150 208"; DM="150 268"; LIST="600 350"
  THREAD="390 672"; PANE="820 350"; PANE_CLOSE="1000 28"
else
  OFF="100 268"; TOWN="111 402"; IMG="104 338"; SCROLL="102 370"; DM="120 498"; LIST="640 380"
  THREAD="462 578"; PANE="800 350"; PANE_CLOSE="970 122"
fi
click() { xdotool mousemove --window $W $1 $2 click 1; }
wheel() { xdotool mousemove --window $W ${3:-$LIST}; local i; for i in $(seq 1 $2); do xdotool click --repeat 5 --delay 20 $1; sleep 0.4; done; }

sampler_start() { ( peak=0; while :; do m=$(mem); p=${m%% *}; [ "$p" -gt "$peak" ] && peak=$p && echo $peak > $S/peak-$WHO; sleep 1; done ) & SAMPLER=$!; echo $SAMPLER > $S/sampler-$WHO.pid; echo 0 > $S/peak-$WHO; }
sampler_stop() { kill $(cat $S/sampler-$WHO.pid) 2>/dev/null; cat $S/peak-$WHO; }

scenario() { # name, then commands via function
  local name=$1; shift
  local c0=$(cpu); local t0=$(date +%s.%N); sampler_start
  "$@"
  sleep 3
  local pk=$(sampler_stop); local c1=$(cpu); local t1=$(date +%s.%N)
  local m=$(mem)
  printf '%-10s cpu=%6.1fs wall=%5.0fs pss_end=%7d rss_end=%7d pss_peak=%7d\n' "$name" \
    "$(awk -v a=$c0 -v b=$c1 'BEGIN{print (b-a)/100}')" "$(awk -v a=$t0 -v b=$t1 'BEGIN{print b-a}')" ${m%% *} ${m##* } $pk | tee -a $OUT
}

W=$(win); [ -n "$W" ] && { click $OFF; sleep 3; }
# --- startup: from launch to visually complete (screenshot equals the settled frame) ---
kill_all
T0=$(date +%s.%N); launch
W=""; until [ -n "$W" ]; do sleep 0.1; W=$(win); done
TW=$(date +%s.%N)
for i in $(seq 0 99); do import -window $W $S/st-$WHO-$i.png 2>/dev/null; echo "$(date +%s.%N)" > $S/st-$WHO-$i.t; sleep 0.15; done
FINAL=$S/st-$WHO-99.png
for i in $(seq 0 99); do
  d=$(compare -metric AE -fuzz 8% $S/st-$WHO-$i.png $FINAL null: 2>&1 | awk '{print int($1)}')
  if [ "${d:-999999}" -lt 2000 ]; then printf 'startup    window=%.2fs visually_complete=%.2fs\n' "$(awk -v a=$T0 -v b=$TW 'BEGIN{print b-a}')" "$(awk -v a=$T0 -v b=$(cat $S/st-$WHO-$i.t) 'BEGIN{print b-a}')" | tee -a $OUT; break; fi
done
rm -f $S/st-$WHO-*.png $S/st-$WHO-*.t
sleep 5

idle() { sleep 120; }
scroll_test() { click $SCROLL; sleep 4; wheel 4 150; wheel 5 150; }
image_test() { click $IMG; sleep 6; wheel 4 150; wheel 5 150; wheel 4 150; }
# Off-Topic's newest root is a 30+ reply thread (see docs/dev/testing.md, Plan 4a).
thread_open() { click $OFF; sleep 4; click $THREAD; sleep 4; wheel 4 40 "$PANE"; wheel 5 40 "$PANE"; click $PANE_CLOSE; sleep 2; }
switch5() { local c; for c in "$TOWN" "$IMG" "$SCROLL" "$DM" "$OFF"; do click $c; sleep 3; done; }

click $OFF; sleep 4
scenario idle idle
scenario scroll scroll_test
scenario images image_test
scenario switch switch5
scenario thread thread_open
click $OFF; sleep 2
echo done >> $OUT
