#!/bin/sh
# plays the ALSA test sample three times once SSH should be up
W=/usr/share/sounds/alsa/Front_Center.wav
[ -f "$W" ] || exit 0
for i in 1 2 3; do
  aplay "$W" >/dev/null 2>&1
  sleep 0.8
done
exit 0
