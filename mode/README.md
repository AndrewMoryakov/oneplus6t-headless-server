# phone-mode

Three power modes of a OnePlus 6T used without its screen. One program in Rust
without dependencies. It does its work and leaves: nothing runs all the time.

| | economical | balanced | performance |
|---|---|---|---|
| small cores, top | 1.32 GHz | as found (1.77) | as found |
| big cores, top | 1.36 GHz | as found (2.65) | as found |
| processor governor | as found | as found (schedutil) | performance |
| graphics chip | top 520 MHz | as found (257 to 710) | held at the top |
| boost of real-time threads | 128 | as found (1024) | as found |
| Wi-Fi power saving | as found | as found (on) | off |

*Balanced* means the values the phone had before another mode was applied, so it
keeps what was set by other means, and after a start it writes nothing at all.
No mode raises a top frequency, so no mode draws a higher peak than balanced.
*Performance* holds only while a charger offers an ampere or more; without it
the phone works as balanced. `set performance anyway` keeps it on the battery
too: the panel offers that, the slider does not.

Measured on one phone, on the battery. At rest *economical* draws the same as
*balanced*, about 63 mA. With all eight cores busy it stayed at 0.34 A. *Performance*
at rest draws about 195 mA. `measure.sh` makes a longer comparison and has not
been run yet. `measure.sh short CMD [ARGS]` compares economical and balanced for
a command of your own, in about ten minutes and four runs of it; without the
charger the command has to keep to the small cores (`taskset 0f`). A real charger has not been tried, only a simulated event.

```sh
phone-mode                  # the chosen mode and the one at work
phone-mode set economical   # choose; it stays after a restart
phone-mode set performance anyway   # on the battery as well
phone-mode slider           # where the slider on the side stands
```

The panel shows the same choice on its System page, `phone-buttons` sets it from
the slider on the side.

## Install

Build for `aarch64-unknown-linux-musl` as the other programs here, then on the
phone, as root:

```sh
install -m 755 phone-mode /usr/local/bin/
install -m 644 phone-mode.service /etc/systemd/system/
install -d /etc/udev/rules.d && install -m 644 90-phone-mode.rules /etc/udev/rules.d/
systemctl daemon-reload && udevadm control --reload && systemctl enable --now phone-mode
```

To remove: `phone-mode set balanced`, `systemctl disable phone-mode`, delete the
three files and `/etc/phone-mode`. It needs `iw`.
