# phone-power: what the battery goes on

The battery gauge measures the phone as a whole. This program notes once a minute
what the phone was doing meanwhile, and the Battery page of the
[panel](../panel/) puts the two side by side: how long the phone has been off the
charger, the draw over time, and under it sleep, camera, lamp, Wi-Fi traffic,
the switched parts and the busiest programs.

What it cannot do: say how many milliamps one program or one part takes. Programs
are compared by processor time, which is only a part of the draw. A service that
ended between two looks is named from what systemd wrote in the journal; shorter
runs than it writes about are counted with the kernel. A sleeping phone
runs nothing, so a sleep shows as one stretch with the charge it cost.

Sleep, camera and processor time are counted by the kernel, so nothing between two
looks is lost. The lamp is only looked at once a minute: a flash of a few seconds
usually goes unseen.

The record begins when the program is installed; earlier hours cannot be
recovered. It is kept in `/var/lib/phone-power/log`, halved when it passes 8 MB.

## Install

```sh
cargo build --release --target aarch64-unknown-linux-musl
install -m 755 phone-power /usr/local/bin/
install -m 644 phone-power.service /etc/systemd/system/
systemctl enable --now phone-power.service
```

## Use

```sh
phone-power report 24    # the last day as JSON, which is what the panel reads
```
