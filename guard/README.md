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

It does nothing for the first 5 minutes after the start (disk) or 10 (radio), when
the owner switched Wi-Fi off, or, for the radio, while a computer is connected by
cable. A restart because of the radio waits for a picture being taken.

## Install

The panic has to restart the phone, and systemd should feed a watchdog for the
hangs it can see:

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

The scan needs the package `iw`, without it only the interface and the modem are
checked. Build it like [phone-buttons](../buttons/README.md#install), copy the
program to `/usr/local/bin/phone-guard` and the unit to `/etc/systemd/system/`, then
`systemctl enable --now phone-guard`. To see first what it would do, add `--report`
to `ExecStart`: it then only writes to the kernel log (`dmesg | grep phone-guard`).

## What was checked

A frozen test file system made it restart the phone for real, with the waiting
times shortened; the phone was back in about a minute. The radio cases were only
tried with invented faults, never with a dead modem. A CPU stuck for good was not
tried at all.
