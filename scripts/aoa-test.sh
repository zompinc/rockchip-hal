#!/bin/sh
# The AOA test, end to end (docs/usb.md): with an Android device plugged into
# the board's host port and reachable over adb (Wi-Fi debugging, since its USB
# is the board's), starts the echo app, runs dram-usb-host through
# rockchip-run, taps OK when Android asks whether the app may take the
# accessory, and says PASS when the board gets its greeting echoed back.
#
#   ADB_SERIAL=<ip:port> [ROCKCHIP_PORT=COMn] scripts/aoa-test.sh [log dir]
#
# Build and install the app first: scripts/build-aoa-echo.sh, adb install -r.
set -u
: "${ADB_SERIAL:?set ADB_SERIAL to the Android device's adb serial}"
export MSYS_NO_PATHCONV=1
here=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$here/target/aoa-test}
mkdir -p "$out"
adb() { command adb -s "$ADB_SERIAL" "$@"; }

adb logcat -c
# The accessory dialog stays hidden behind a lock screen: wake the device
# and dismiss the lock (one without a PIN) now and before each look.
awake() {
  adb shell input keyevent KEYCODE_WAKEUP
  adb shell wm dismiss-keyguard
}
awake
adb shell am start -n com.zomp.rockchiphal.aoaecho/.MainActivity > /dev/null
# adb itself, not the function: $! must be the process to kill.
command adb -s "$ADB_SERIAL" logcat -v time -s AoaEcho:I > "$out/android.log" 2>&1 &
logcat=$!
(cd "$here" && cargo run -q --release --features usb --bin dram-usb-host -- \
  --until "usb-host: done|usb-host: failed|panic" \
  --timeout 150) > "$out/board.log" 2>&1 &
board=$!

# Tap OK (button1) on the accessory dialog, one that names rockchip-hal,
# whenever it shows, while the board runs.
while kill -0 $board 2> /dev/null; do
  awake
  adb shell uiautomator dump /sdcard/aoa-ui.xml > /dev/null 2>&1
  ui=$(adb shell cat /sdcard/aoa-ui.xml 2> /dev/null)
  case $ui in
    *rockchip-hal*android:id/button1* | *android:id/button1*rockchip-hal*)
      b=$(printf '%s' "$ui" | tr '>' '\n' | grep 'android:id/button1' |
        sed 's/.*bounds="\[\([0-9]*\),\([0-9]*\)\]\[\([0-9]*\),\([0-9]*\)\]".*/\1 \2 \3 \4/')
      set -- $b
      if [ $# -eq 4 ]; then
        adb shell input tap $((($1 + $3) / 2)) $((($2 + $4) / 2))
        echo "aoa-test: tapped OK"
      fi
      ;;
  esac
  sleep 2
done
wait $board
kill $logcat 2> /dev/null

grep -a 'usb-host' "$out/board.log" | sed 's/^/board: /'
sed 's/^/android: /' "$out/android.log" | grep -v '^android: ---'
if grep -aq 'accessory: got .*echo: hello from rockchip-hal' "$out/board.log"; then
  echo "aoa-test: PASS"
else
  echo "aoa-test: FAIL (logs in $out)"
  exit 1
fi
