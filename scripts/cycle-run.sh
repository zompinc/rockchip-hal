#!/bin/sh
# Power-cycles the board by hibernating the PC, then runs one program on it:
# the only reset that brings the RK3566's boot ROM back (docs/bench.md).
#
# Follows the zomp-bench convention for a shared PC: waits while another
# session's ~/.claude/bench/*-busy.txt or *-disrupt.txt counts, and marks
# its own hibernate in rockchip-hal-disrupt.txt until the run ends.
#
# After a Linux boot (rockchip-run --linux), the next hibernate leaves the
# boot ROM unable to run code, and the one after brings it back
# (docs/bench.md), so when the boot ROM is not ready the script hibernates
# once more and runs again.
#
# The PC must wake itself. WAKE_HOST names an always-on machine reachable
# by ssh whose WAKE_SCRIPT (default /root/wake-pc.sh) waits for the PC to
# sleep, sends it a Wake-on-LAN packet, and logs "up again", "giving up" or
# "never went" to /tmp/wake-pc.log.
#
# Usage: WAKE_HOST=root@router ROCKCHIP_PORT=COM3 \
#          scripts/cycle-run.sh <log> <cargo run args...>
set -u
log=${1:?usage: cycle-run.sh <log> <cargo run args...>}
shift
: "${WAKE_HOST:?set WAKE_HOST to the machine that wakes this PC}"
wake_script=${WAKE_SCRIPT:-/root/wake-pc.sh}
wake_log=${WAKE_LOG:-/tmp/wake-pc.log}
bench="$HOME/.claude/bench"
me=rockchip-hal
mkdir -p "$bench"

# Waits while another session's file of this kind exists, unless its end
# time (line 1, ISO 8601 UTC) is over 10 min past.
wait_for() {
  while :; do
    busy=
    for f in "$bench"/*-"$1".txt; do
      [ -f "$f" ] || continue
      case $f in "$bench/$me-"*) continue ;; esac
      end=$(head -1 "$f" | tr -d '\r')
      end_s=$(date -d "$end" +%s 2>/dev/null || echo 0)
      [ $((end_s + 600)) -gt "$(date +%s)" ] && busy="$f until $end"
    done
    [ -z "$busy" ] && return
    echo "$(date -u +%FT%TZ) waiting: $busy" >> "$log.wait"
    sleep 10
  done
}

# Another host-wide action first, then claim the PC, then wait for running
# tests: writing before waiting leaves no gap for a test to start in, and
# tests back off when they see this file.
wait_for disrupt
trap 'rm -f "$bench/$me-disrupt.txt"' EXIT
{
  date -u -d '+25 min' +%Y-%m-%dT%H:%M:%SZ
  echo "hibernating the PC (up to twice) to power-cycle the RK3566, then one run"
} > "$bench/$me-disrupt.txt"
wait_for busy

ssh_wake() { timeout 15 ssh -o BatchMode=yes "$WAKE_HOST" "$@" 2>/dev/null; }

# Hibernates the PC and waits until it is awake again.
cycle() {
  ssh_wake "rm -f $wake_log; setsid $wake_script </dev/null >/dev/null 2>&1 & sleep 1"
  shutdown //h
  until ssh_wake "grep -q 'up again\|giving up\|never went' $wake_log"; do sleep 3; done
  # USB settles after the wake.
  sleep 8
}

for attempt in 1 2; do
  cycle
  cargo run --release "$@" > "$log" 2>&1
  status=$?
  grep -q 'the boot ROM is not ready' "$log" || break
  echo "$(date -u +%FT%TZ) boot ROM not ready after hibernate $attempt" >> "$log.wait"
done
exit $status
