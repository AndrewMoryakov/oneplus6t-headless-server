# phone-charge

Keeps the battery of a OnePlus 6T between two levels while it stays on a charger
for months. One program in Rust without dependencies.

```sh
phone-charge               # the state in one line
phone-charge set 50 70     # rest at 70 %, charge again at 50 %
phone-charge set off       # no limit: this is how it starts out
phone-charge full          # charge to 100 % once, then the levels again
```

The levels are per cent from 20 to 95, at least 5 apart. A change by `set LOW
HIGH` is taken up within a minute, `set off` and `full` act at once.

## How

The charger driver (`qcom_smbx`) has no charge threshold. It has a switch: `0`
written to the charger's `status` suspends the USB input, any other value resumes
it. While the input is suspended the phone runs on its battery with the cable in,
so the battery goes slowly down to the lower level and is charged again.

**The whole program has not run on a phone yet**: only its tests have. What it does
is read from the driver's source. Run `check.sh` first.

While the input is suspended the charger is expected to read as absent
(`online` 0). Programs that look for a charger then behave as on the battery:
`phone-mode` leaves *performance*, a picture is processed on the small cores.

## When it does not rest

The input is resumed

- at the start of the service and at its end: stop, crash, kill, hang;
- under 3.6 V, whatever the percentage says, and for half an hour after that,
  then on until the upper level;
- when the battery cannot be read or says something impossible;
- when the levels are `off`, missing or damaged;
- while the phone may fall asleep (`phone-buttons sleep on`, or sxmo without its
  `sxmo.nosuspend`): a sleeping phone cannot watch its battery.

A rest also does not *begin* while `photo.sh` is at work: it looks for a charger
once, and may be about to load all cores.

After a start of the service or of the phone, a level between the two is charged
up to the upper one.

## What it cannot cover

- Resting means the battery alone. The voltage is looked at once a minute, which
  cannot catch a collapse that takes seconds, and an old battery can collapse: this
  phone switched off with all cores at work, starting from 3.7 V, which is about
  where it stands at 50 %. Pictures are held back to the small cores; other heavy
  work is limited only by the *economical* power mode. A higher lower level leaves
  more room.
- A sleep put on by other means (`systemctl suspend`, a write to
  `/sys/power/state`) while the input is suspended: the battery then drains until
  something wakes the phone.
- The driver does not reset the switch when it starts. The service resumes the
  input at every start, but a phone that crashed while resting and does not get as
  far as the service stays on its battery. Whether the switch survives a restart
  at all has not been tried. The line the service logs before it first writes
  tells: `charger online 0` with the cable in means it did.
- A cable pulled and put back while resting: the driver sets the current limit for
  a new plug only when the input is open, so the next charge may be slow.

## Install

Build for `aarch64-unknown-linux-musl` as the other programs here, then on the
phone, as root, with the charger in:

```sh
sh check.sh                # 3 minutes; go on only if it says SUSPENDS, online 0, RESUMES
install -m 755 phone-charge /usr/local/bin/
install -m 644 phone-charge.service /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now phone-charge
phone-charge set 50 70
```

To remove: `systemctl disable --now phone-charge` (this resumes the input), then
delete the two files and `/etc/phone-charge`.

## Why not something ready-made

TLP (GPL-2.0-or-later, packaged) and UPower (GPL-2.0-or-later, on the phone) limit
charging through `charge_control_*_threshold`, which this driver does not have;
so do the laptop tools `batlimit` and `batctl`. Neither Alpine 3.24 nor
postmarketOS v26.06 packages anything else for it (their indexes searched on
2026-12-25).

The driver takes the voltage a full battery is charged to from the device tree
(`voltage-max-design-microvolt`). Lowering it holds a lower level without cycling
and with the charger still in use, but it means a changed boot image on a phone
without a screen, one fixed level and no `full`.

A kernel change that adds `charge_behaviour` to it, with a
mode that stops charging and still runs the phone from the charger, is
[proposed](https://gitlab.com/sdm845-mainline/linux/-/merge_requests/149) and not
merged. That would be the better switch: once the kernel here has it, this program
should use it.
