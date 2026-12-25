# phone-guard

Restarts the phone after two kinds of hang that a watchdog fed by systemd does not
see, because the system itself is still alive. One program in Rust without
dependencies.

- **Disk.** It writes and flushes a few bytes every minute. A write that has not
  finished for three minutes ends in a kernel panic, because an orderly restart
  would wait for the same disk.
- **Radio.** The interface or the modem's processor is gone, or Wi-Fi can no longer
  scan. Being far from the router is not that, a scan works everywhere. Wi-Fi is
  switched off and on first, then the phone restarts, at most twice in a row.
  An interface that was never there is not missed, so on a machine without Wi-Fi
  nothing happens. That `wlan0` was there is kept in
  `/var/lib/phone-guard/wlan0-seen`: a phone whose Wi-Fi does not come up at a
  start is restarted all the same. Without `systemctl` nothing is restarted for
  the radio.

It also makes one mild repair, being without a network never restarts the phone:

- **No network.** The radio works, but for 10 minutes in a row the phone has had no
  network: a saved Wi-Fi network is in sight and `wlan0` is not connected or has no
  IPv4 address, or the gateway stopped answering ping (only a gateway that answered
  before counts, some routers never do). Wi-Fi is switched off and on, then not
  again for 30 minutes. A network that is out of range or a router that is switched
  off is left alone. If Wi-Fi does not come back on within 10 minutes, that is a dead
  radio, see above. Nothing is done while a computer is connected by cable or
  a picture is being taken. It asks `nmcli` and `busybox ip` and `ping`.
- **A network given up.** After a failed WPA handshake with nobody to ask for the
  password, as on a phone without a screen, NetworkManager 1.52 no longer joins
  that network by itself, and switching Wi-Fi off and on does not change that.
  So if `wlan0` has no link a minute after the guard has switched, it runs
  `nmcli connection up` for the saved networks in sight, once, until one works.
  Those set not to connect by themselves are left out. A failure is only written
  to the log and never leads to a restart.

A sleep of the phone starts the counting for the radio anew, so that the moment
the network needs after a wake is not held against it. A phone that is woken only
for about a minute at a time is therefore never restarted for its radio.

It does nothing for the first 5 minutes after the start (disk) or 10 (radio), when
the owner switched Wi-Fi off, or, for the radio, while a computer is connected by
cable. A restart because of the radio waits for a picture being taken.

## Install

First the settings, as root. The panic has to restart the phone, and systemd
should feed a watchdog for the hangs it can see:

```sh
echo softdog > /etc/modules-load.d/50-self-restart.conf

cat > /etc/sysctl.d/50-self-restart.conf <<'EOF'
kernel.panic = 10
kernel.panic_on_oops = 1
kernel.panic_on_rcu_stall = 1
EOF

mkdir -p /etc/systemd/system.conf.d
cat > /etc/systemd/system.conf.d/50-self-restart.conf <<'EOF'
[Manager]
WatchdogDevice=/dev/watchdog1
RuntimeWatchdogSec=60
RebootWatchdogSec=3min
EOF
```

`/dev/watchdog1` is softdog here. Do not use `/dev/watchdog0`, the hardware timer:
when it fired, my phone stayed off until I pressed the buttons.

Now restart the phone, so that all of this is in effect, and check it:

```sh
sysctl kernel.panic    # must say: kernel.panic = 10
```

With 0 a panic would leave the phone standing there. The guard does not panic then,
it only writes to the kernel log that the setting is missing.

Then the program. The scan needs the package `iw`, without it only the interface
and the modem are checked. Build it like
[phone-buttons](../buttons/README.md#install), copy the program to
`/usr/local/bin/phone-guard` and the unit to `/etc/systemd/system/`, then
`systemctl enable --now phone-guard`. Do this with Wi-Fi up: that is when it
learns that there is a radio to miss. To see first what it would do, add `--report`
to `ExecStart`: it then only writes to the kernel log (`dmesg | grep phone-guard`).

## What was checked

A frozen test file system made it restart the phone for real, with the waiting
times shortened; the phone was back in about a minute. The radio cases were only
tried with invented faults (`cargo test`: a made-up `/sys` and scripts in place
of `nmcli`, `iw` and `systemctl`), never with a dead modem. Asking for the saved
network has not been tried on the phone. Switching Wi-Fi off and on with
the same commands brought the network back after 4 seconds; the guard has not met a
really lost network yet. A CPU stuck for good was not tried at
all.
