#!/bin/sh
# measure.sh: what the three power modes cost and give. As root, on the battery, about 70 minutes. Nobody may use the
# panel, SSH or the keys meanwhile. Starts itself as a service and returns at once; the results go to /root.
# Every mode twice, in mirrored order against drift: 5 min at rest, a fixed job on the four small cores, a fixed job on
# one big core. "psoff" is balanced with only Wi-Fi power saving off: it tells that apart from the rest of performance.
# Stopping (systemctl stop phone-mode-measure), a kill or an abort puts everything back; a restart does too.
# phone-mode is taken from beside this script, else the installed one.
H=$(cd "$(dirname "$0")" && pwd); ME=$H/$(basename "$0"); U=phone-mode-measure
P=$H/phone-mode; [ -x "$P" ] || P=/usr/local/bin/phone-mode
B=$(grep -l '^Battery' /sys/class/power_supply/*/type | head -1); B=${B%/type}
T=/run/mode-measure
die() { echo "error: $*"; exit 1; }
online() { cat /sys/class/power_supply/*/online 2>/dev/null | grep -q 1; }
[ "$(id -u)" = 0 ] || die "run as root"

if [ "$1" = restore ]; then
	rm -f /run/phone-mode/hold
	[ -f $T.ps ] && iw dev wlan0 set power_save "$(cat $T.ps)" && rm -f $T.ps
	exec "$P" apply
fi

if [ "$1" != run ]; then
	[ -x "$P" ] || die "no phone-mode"
	online && die "take the charger out"
	[ "$(cat $B/capacity)" -ge 50 ] && [ "$(cat $B/voltage_now)" -ge 3800000 ] || die "charge first: 50 % and 3.8 V are needed"
	flock -n /run/phone-photo.lock true || die "the camera is in use"
	systemctl is-active -q $U && die "already running"
	OUT=/root/mode-measure-$(date +%Y%m%d-%H%M).txt
	systemctl stop $U-undo.timer 2>/dev/null
	systemd-run --unit=$U-undo --collect --on-active=140min /bin/sh "$ME" restore || die "no undo timer"
	systemd-run --unit=$U --collect -p RuntimeMaxSec=7800 -p "ExecStopPost=/bin/sh $ME restore" /bin/sh "$ME" run "$OUT" || die "did not start"
	echo "running, about 70 minutes: $OUT (ends with the word done). Leave the phone alone and close this session."
	exit 0
fi

OUT=$2; S=${OUT%.txt}.samples
exec >> "$OUT" 2>&1
: > "$S"
mkdir -p /run/phone-mode; : > /run/phone-mode/hold
iw dev wlan0 get power_save | awk '{print $NF}' > $T.ps
"$P" apply balanced
hottest() { hot=0; for z in /sys/class/thermal/thermal_zone*/temp; do read t < $z 2>/dev/null && [ "$t" -gt $hot ] && hot=$t; done; }
# watch BLOCK MODE PHASE CMD...: a sample a second while CMD runs; leaves when the battery sags or somebody interferes
watch() {
	tag="$1 $2 $3"; shift 3
	rm -f $T.done; { "$@" > $T.load; : > $T.done; } &
	n=0; hot=0
	while [ ! -e $T.done ]; do
		read i < $B/current_now; read v < $B/voltage_now; read bt < $B/temp
		[ $((n % 5)) != 0 ] || hottest
		echo "$tag $i $v $hot $bt" >> "$S"
		[ "$v" -ge 3450000 ] || { echo "ABORTED in $tag: $v uV"; exit 1; }
		[ "$bt" -le 450 ] && [ "$hot" -le 80000 ] || { echo "ABORTED in $tag: too warm ($hot, battery $bt)"; exit 1; }
		online && { echo "ABORTED in $tag: a charger was plugged in"; exit 1; }
		n=$((n + 1)); sleep 1
	done
	echo "  $tag ended: $(who)"
}
who() { echo "panel agents $(pgrep -f 'pp-agent\.' | wc -l), ssh sessions $(pgrep -f 'sshd-session|sshd: ' | wc -l), photo lock $(flock -n /run/phone-photo.lock true && echo free || echo TAKEN)"; }

echo "start $(date '+%F %T'), battery $(cat $B/capacity) %, $(cat $B/voltage_now) uV; $(who)"
# the jobs are sized once, in balanced: about 60 s on the small cores and 40 s on one big one
sleep 30
t=$(taskset 0f "$P" load 4 200); N4=$(awk "BEGIN { printf \"%d\", 200 * 60 / ($t + 0.05) }")
t=$(taskset 10 "$P" load 1 200); N1=$(awk "BEGIN { printf \"%d\", 200 * 40 / ($t + 0.05) }")
echo "jobs: 4 small cores x $N4 million, 1 big core x $N1 million"
block=0
for mode in economical balanced performance psoff psoff performance balanced economical; do
	block=$((block + 1))
	if [ $mode = psoff ]; then "$P" apply balanced; iw dev wlan0 set power_save off; else iw dev wlan0 set power_save "$(cat $T.ps)"; "$P" apply $mode anyway; fi
	echo "block $block $mode at $(date +%T); $(who); wifi $(iw dev wlan0 get power_save | awk '{print $NF}'); tops $(cat /sys/devices/system/cpu/cpufreq/policy*/scaling_max_freq | tr '\n' ' ')"
	sleep 30
	watch $block $mode rest sleep 300
	[ $mode = psoff ] && continue
	sleep 15
	watch $block $mode small taskset 0f "$P" load 4 $N4; echo "time $block $mode small $(cat $T.load)" | tee -a "$S"
	sleep 45
	watch $block $mode big taskset 10 "$P" load 1 $N1; echo "time $block $mode big $(cat $T.load)" | tee -a "$S"
	sleep 45
done
echo
echo "block mode phase   samples  mean mA  mean W  lowest V  hottest C"
awk '$1 != "time" { k = sprintf("%s %-12s %-5s", $1, $2, $3); m = sprintf("%-12s %-5s", $2, $3); mA = -$4 / 1000; W = mA * $5 / 1e9
	for (i = 0; i < 2; i++) { x = i ? "all " m : k; n[x]++; I[x] += mA; P[x] += W; if (!(x in low) || $5 < low[x]) low[x] = $5; if ($6 > hot[x]) hot[x] = $6 } }
	$1 == "time" { m = sprintf("%-12s %-5s", $3, $4); sec["all " m] += $5; jobs["all " m]++; sec[sprintf("%s %s", $2, m)] = $5; jobs[sprintf("%s %s", $2, m)] = 1 }
	END { for (x in n) { line = sprintf("%-24s %6d  %7.1f  %6.2f  %8.2f  %6.1f", x, n[x], I[x] / n[x], P[x] / n[x], low[x] / 1e6, hot[x] / 1000)
		if (jobs[x]) { s = sec[x] / jobs[x]; line = line sprintf("   job %.1f s, %.2f mAh, %.0f J", s, I[x] / n[x] * s / 3600, P[x] / n[x] * s) }
		print line } }' "$S" | sort
echo "done $(date '+%F %T'), battery $(cat $B/capacity) %"
