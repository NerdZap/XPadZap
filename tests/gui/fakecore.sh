#!/bin/sh
# A stand-in engine for the window tests: one Series pad; `version` fails the first FAKE_FAILS times (counted in $FAKE_DIR/n), then answers.
D="${FAKE_DIR:-/tmp}"
case "$1" in
status)
 echo '{"version":"0.1.0","devices":[{"bus":1,"address":123,"vid":"045e","pid":"0b12","firmware":"5.23","name":"Xbox Series X|S controller (model 1914)","code":"MERL","level":"limited","readable":true,"downgrade":false,"offers":[{"file":"a","version":"5.23.6","direction":"same","downloaded":true,"corrupt":false}]}],"usb_error":"","flash_enabled":true,"fw_dir":"/tmp/fw"}';;
version)
 n=$(cat "$D/n" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$D/n"; date +%s.%N >> "$D/times"
 sleep 1
 if [ "$n" -le "${FAKE_FAILS:-0}" ]; then echo '{"ok":false,"error":"no answer yet"}'; else echo '{"ok":true,"version":"5.23.6","parts":[],"unfinished":false,"restored":true}'; fi;;
esac
