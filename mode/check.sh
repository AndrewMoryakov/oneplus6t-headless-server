#!/bin/sh
# check.sh [slider | charger]: does phone-mode do on this phone what it says. As root.
#   check.sh           30 s: what each mode sets, and whether balanced brings everything back. Nothing has to be installed
#   check.sh slider    40 s: somebody moves the slider to all three places
#   check.sh charger   60 s: somebody pulls the charger and puts it back; phone-mode must be installed
H=$(cd "$(dirname "$0")" && pwd); P=$H/phone-mode; [ -x "$P" ] || P=/usr/local/bin/phone-mode
[ "$(id -u)" = 0 ] && [ -x "$P" ] || { echo "error: run as root, with phone-mode beside this script or installed"; exit 1; }
supplies() { for d in /sys/class/power_supply/*; do echo "  ${d##*/}: type $(cat $d/type) online $(cat $d/online 2>/dev/null) current_max $(cat $d/current_max 2>/dev/null) usb_type $(cat $d/usb_type 2>/dev/null)"; done; }
values() {
	for p in /sys/devices/system/cpu/cpufreq/policy*; do echo "  ${p##*/}: $(cat $p/scaling_governor) $(cat $p/scaling_min_freq)-$(cat $p/scaling_max_freq)"; done
	g=$(echo /sys/class/devfreq/*.gpu); echo "  gpu: $(cat $g/min_freq)-$(cat $g/max_freq)"
	echo "  rt boost: $(cat /proc/sys/kernel/sched_util_clamp_min_rt_default)"; echo "  wifi: $(iw dev wlan0 get power_save)"
}
# "performance anyway" is two words, the choice is put back whole ($kept unquoted below)
kept=$("$P" status | awk '{print ($1 == "performance" ? $1 " " $3 : $1)}')
# the undo timer is stopped once everything is back. One still waiting belongs to a check that was cut short, and what
# that one found would be lost by starting over it
U=phone-mode-check-undo
[ "$1" = slider ] || ! systemctl is-active -q $U.timer || { echo "error: an interrupted check is still to be undone, wait 5 minutes"; exit 1; }
case $1 in
slider)
	echo "move the slider: top, middle, bottom"; last=
	for i in $(seq 40); do s=$("$P" slider); [ "$s" = "$last" ] || echo "$(date +%T) $s"; last=$s; sleep 1; done ;;
charger)
	systemd-run --unit=$U --collect --on-active=5min "$P" set $kept || exit 1
	since=$(date '+%F %T'); "$P" set performance
	udevadm monitor --udev --subsystem-match=power_supply & M=$!
	echo "pull the charger now, wait 20 s, put it back"
	for i in $(seq 12); do sleep 5; echo "$(date +%T) status: $("$P" status)"; supplies; done
	kill $M; journalctl -u phone-mode --since "$since" --no-pager | tail -20; "$P" set $kept && systemctl stop $U.timer ;;
"")
	systemd-run --unit=$U --collect --on-active=5min "$P" apply || exit 1
	echo "status: $("$P" status)"; supplies
	"$P" apply balanced; before=$(values); echo "--- balanced"; echo "$before"
	for m in economical "performance anyway" balanced; do
		"$P" apply $m; echo "--- $m"; values
	done
	[ "$(values)" = "$before" ] && echo "RESTORED: the same as before" || echo "NOT RESTORED"
	echo "slider: $("$P" slider)"
	"$P" apply && systemctl stop $U.timer ;;
*) echo "error: slider, charger or nothing"; exit 1 ;;
esac
