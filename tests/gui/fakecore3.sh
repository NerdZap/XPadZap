#!/bin/sh
# Third stand-in engine: a readable Series pad whose newest firmware (5.23.6, the one on it) is NOT downloaded; `version` takes 2 s.
case "$1" in
status)
 echo '{"version":"0.1.0","devices":[{"bus":1,"address":123,"vid":"045e","pid":"0b12","firmware":"5.23","name":"Xbox Series X|S controller (model 1914)","code":"MERL","level":"limited","readable":true,"downgrade":true,"offers":[{"file":"a","version":"5.23.6","direction":"same","downloaded":false,"corrupt":false},{"file":"b","version":"5.17.1","direction":"downgrade","downloaded":false,"corrupt":false}]}],"usb_error":"","flash_enabled":true,"fw_dir":"/tmp/fw"}';;
version)
 sleep 2
 echo '{"ok":true,"version":"5.23.6","parts":[],"unfinished":false,"restored":true}';;
esac
