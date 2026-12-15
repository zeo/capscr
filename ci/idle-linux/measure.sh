#!/usr/bin/env bash
# idle memory and wakeup probe for a linux capscr build, on a throwaway X server:
#   dbus-run-session -- xvfb-run -a -s "-screen 0 1600x1000x24" ci/idle-linux/measure.sh <capscr> [settle s]
# build with --features devtools so CAPSCR_HOME isolates the profile. it launches the
# binary, samples tray idle (prewarmed hidden hub), opens the hub with a bare second
# launch, closes it with WM_DELETE_WINDOW and samples again. never run it on a desktop
# with a real capscr open: the second launch would surface that instance instead.
set -u
BIN=$(readlink -f "$1"); SETTLE=${2:-20}
HERE=$(cd "$(dirname "$0")" && pwd)
export CAPSCR_HOME=$(mktemp -d)
# xvfb has no StatusNotifier host, and on a tray-less desktop capscr shows the hub after 15 s
# so it stays reachable. dismiss that banner up front to model a desktop with a tray; set
# CAPSCR_IDLE_TRAYLESS=1 to keep the tray-less behaviour instead
if [ -z "${CAPSCR_IDLE_TRAYLESS:-}" ]; then
  mkdir -p "$CAPSCR_HOME/config"
  printf '[ui]\ntray_hint_dismissed = true\n' >"$CAPSCR_HOME/config/config.toml"
fi
sample() {
  local pid=$1 tag=$2
  local rss anon file pss thr
  rss=$(awk '/^VmRSS/{print $2}' /proc/$pid/status)
  anon=$(awk '/^RssAnon/{print $2}' /proc/$pid/status)
  file=$(awk '/^RssFile/{print $2}' /proc/$pid/status)
  pss=$(awk '/^Pss:/{print $2}' /proc/$pid/smaps_rollup)
  thr=$(awk '/^Threads/{print $2}' /proc/$pid/status)
  printf '%-22s rss=%6d KiB anon=%6d KiB file=%6d KiB pss=%6d KiB threads=%s\n' "$tag" "$rss" "$anon" "$file" "$pss" "$thr"
}
ticks() { awk '{print $14+$15}' /proc/$1/stat; }
# voluntary+involuntary context switches of every thread, as "name count"
switches() { for t in /proc/$1/task/*; do printf '%s %s\n' "$(tr ' ' _ <$t/comm)" "$(awk '/ctxt_switches/{s+=$2} END{print s}' $t/status)"; done | sort; }
wakeups() { # pid before-file: prints per-thread switch deltas and total
  switches $1 | awk 'NR==FNR{b[$1]+=$2; next} {a[$1]+=$2} END{t=0; for(k in a){d=a[k]-b[k]; t+=d; if(d>0) printf "  %s +%d\n", k, d} printf "  total wakeups: %d\n", t}' "$2" -
}
"$BIN" >"$CAPSCR_HOME/log.txt" 2>&1 &
PID=$!
sleep "$SETTLE"
sample $PID "tray idle"
switches $PID >"$CAPSCR_HOME/sw"; t0=$(ticks $PID); sleep 20; t1=$(ticks $PID)
wakeups $PID "$CAPSCR_HOME/sw"
echo "cpu over 20s idle: $(( (t1-t0)*1000/$(getconf CLK_TCK) )) ms"
"$BIN" >/dev/null 2>&1   # bare second launch surfaces the hub
sleep 8
sample $PID "hub open"
python3 -I "$HERE/xclose.py" capscr >/dev/null
sleep 8
sample $PID "hub closed"
switches $PID >"$CAPSCR_HOME/sw"; t0=$(ticks $PID); sleep 20; t1=$(ticks $PID)
wakeups $PID "$CAPSCR_HOME/sw"
echo "cpu over 20s after close: $(( (t1-t0)*1000/$(getconf CLK_TCK) )) ms"
kill $PID; wait $PID 2>/dev/null
rm -rf "$CAPSCR_HOME"
