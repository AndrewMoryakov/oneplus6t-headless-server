#!/bin/sh
# check.sh [replug]: does the charger's switch do on this phone what the driver's source says. As root, with the charger in.
#   check.sh         3 min: suspends the charger's input for two minutes, resumes it, prints what the kernel says meanwhile
#   check.sh replug  2 min, with somebody at the phone: the cable is pulled and put back while the input is suspended
# Before anything else a timer is set that resumes the input after 6 minutes, whatever becomes of this script or its session;
# leaving the script resumes it at once. Nothing has to be installed; a running phone-charge is stopped and started again.
C=/sys/class/power_supply/pmi8998-charger B=/sys/class/power_supply/bq27411-0 U=charge-check-undo
die() { echo "error: $*"; exit 1; }
[ "$(id -u)" = 0 ] || die "run as root"
case $1 in ""|replug) ;; *) die "replug or nothing" ;; esac
[ "$(cat $C/online)" = 1 ] || die "no charger: put it in"
[ "$(cat $B/capacity)" -ge 40 ] && [ "$(cat $B/voltage_now)" -ge 3800000 ] || die "charge first: 40 % and 3.8 V are needed"
# no picture meanwhile: if 'online' stayed 1, photo.sh would take all cores on the battery, which has switched the phone off
umask 077; exec 9>>/run/phone-photo.lock; flock -n 9 || die "the camera is in use"

resume="echo 1 > $C/status; echo change > $C/uevent"
was=; systemctl is-active -q phone-charge && was=1 && resume="$resume; systemctl start phone-charge"
systemctl stop $U.timer 2>/dev/null
systemd-run --unit=$U --collect --on-active=6min --timer-property=AccuracySec=1s /bin/sh -c "$resume" || die "no undo timer"
systemctl is-active -q $U.timer || die "the undo timer is not there"
M=
finish() { [ -z "$M" ] || kill $M 2>/dev/null; sh -c "$resume"; echo "input resumed"; }
# PIPE: a session that died is noticed at the next line printed, and must not skip the way out
trap finish EXIT; trap 'exit 1' INT TERM HUP PIPE
[ -z "$was" ] || systemctl stop phone-charge

show() { echo "$(date +%T) $1: charger online=$(cat $C/online) status=$(cat $C/status) current_max=$(cat $C/current_max) usb_type=$(cat $C/usb_type 2>&1) | battery $(cat $B/status) $(cat $B/capacity)% $(cat $B/voltage_now)uV $(cat $B/current_now)uA"; }
mark() { echo "--- $1 (uptime $(cut -d' ' -f1 /proc/uptime) s)"; }
udevadm monitor --udev --subsystem-match=power_supply 9>&- & M=$!
sleep 2
show before; m0=$(cat $C/current_max)

mark "writing 0: suspend"
echo 0 > $C/status

if [ "$1" = replug ]; then
	echo ">>> NOW pull the cable, wait 20 s, put it back. You have 60 s."
	for i in $(seq 12); do sleep 5; show suspended; done
	mark "writing 1: resume"
	echo 1 > $C/status; echo change > $C/uevent
	sleep 30; show "resumed 30 s"
	echo
	echo "current_max before $m0, now $(cat $C/current_max). Much lower: the driver did not set the limit again for the new plug."
	echo "Lines 'UDEV ... pmi8998-charger' between the two marks: pulling and plugging are noticed while suspended."
	exit 0
fi

sleep 1; show "suspended 1 s"; sleep 9; show "suspended 10 s"; sleep 50; show "suspended 60 s"; sleep 60; show "suspended 120 s"
on1=$(cat $C/online); i1=$(cat $B/current_now)
grep -q 1 /sys/class/power_supply/*/online && echo "photo.sh would now use ALL cores" || echo "photo.sh would now use the small cores"
mark "a UDEV line for the charger above this mark came by itself; writing 'change' now, as phone-charge does"
echo change > $C/uevent; sleep 5
[ ! -x /usr/local/bin/phone-mode ] || echo "phone-mode: $(/usr/local/bin/phone-mode)"

mark "writing 1: resume"
echo 1 > $C/status; echo change > $C/uevent
sleep 1; show "resumed 1 s"; sleep 9; show "resumed 10 s"; sleep 50; show "resumed 60 s"
on2=$(cat $C/online); i2=$(cat $B/current_now)

echo
[ "$i1" -lt -20000 ] && echo "SUSPENDS: the battery feeds the phone ($i1 uA)" || echo "DOES NOT SUSPEND ($i1 uA while suspended): do not install"
[ "$on1" = 0 ] && echo "online reads 0 while suspended: photo.sh and phone-mode see the battery" || echo "STOP: online stays $on1 while suspended: do not install"
[ "$on2" = 1 ] && [ "$i2" -gt -20000 ] && echo "RESUMES ($i2 uA)" || echo "DID NOT RESUME (online $on2, $i2 uA): pull the cable and put it back, or restart the phone"
echo "current_max before $m0, after $(cat $C/current_max)"
