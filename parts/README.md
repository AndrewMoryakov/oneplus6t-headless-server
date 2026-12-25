# phone-parts

Switches off hardware that a phone without a screen seldom needs, and on again when it
is wanted. One program in Rust without dependencies, it does its work and leaves.
Nothing is off until somebody chooses it. The choice is independent of the power mode
and survives a restart.

| Part | How it is switched |
|---|---|
| `usb` | the USB controller's driver lets the device go: its power domain, clocks and PHY supplies go off. Charging from a computer port (0.5 A) works with it off, a wall charger was not tried |
| `touch` | the touch controller's driver lets it go, both of its supplies go off |
| `bluetooth`, `nfc` | the kernel's radio switch (rfkill) |

USB is the way in when Wi-Fi fails. Chosen off, it is on all the same

- for the first ten minutes after a start,
- while there is no Wi-Fi,
- while a computer talks to the phone over the cable.

With all four off the phone at rest drew 9 mA less, give or take 3, out of 68: one start,
four-minute blocks with them on and off in turn. Which of the four does it was not separated. The screen is not in the list: with the panel
off its interface (DSI) stays powered, the kernel's display driver holds it, and letting
the driver go would take the graphics chip along.

## Install

```sh
cargo build --release --target aarch64-unknown-linux-musl
install -m 755 phone-parts /usr/local/bin/
install -m 644 phone-parts.service phone-parts.timer /etc/systemd/system/
install -D -m 755 50-phone-parts /etc/NetworkManager/dispatcher.d/50-phone-parts
systemctl enable phone-parts.service && systemctl enable --now phone-parts.timer
```

The last file needs NetworkManager's dispatcher service. Without it USB comes back
within ten minutes of Wi-Fi going instead of at once.

## Use

```sh
phone-parts status            # NAME CHOSEN NOW, and why USB is on though chosen off
phone-parts set usb off
```

The [panel](../panel) has the same switches on its Hardware page.
