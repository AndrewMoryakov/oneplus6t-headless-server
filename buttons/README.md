# phone-buttons

Camera and volume on the keys of a phone without a screen. One program in Rust
without dependencies, it runs on the phone as root.

- **Power twice** opens the camera, again closes it. Two minutes without a picture
  close it too.
- **A volume key** takes a picture while the camera is open. The motor buzzes when
  the last frame is in and the phone may move again. While somebody else's picture
  holds the camera (the panel's, say) a press gets two short buzzes and is dropped.
  When the picture has been processed and saved, two soft high notes say it is
  ready; while the next one is being taken they wait for its last frame.
- **Volume keys** otherwise set the speaker: 12 levels, each with its own note,
  and a short buzz for silence.
- **Power once** says how the phone is doing and changes nothing: one to four short
  buzzes 0.4 s apart for the charge in quarters, a long one after them when
  there is no network, and the note of the charge level. It comes half a second after the
  press, when no second press can follow.
- **Power held** for four seconds, until the motor answers, and then let go puts
  the phone to sleep, if `phone-buttons sleep on`. **Off by default**: a sleeping
  phone answers nobody over the network. Four seconds on power wake it again; after
  a shorter press it buzzes once and sleeps on. The alarm of the clock or a charger
  wakes it too. It stays awake, with two long buzzes, while the camera is at work,
  packages are being changed or somebody is logged in over SSH (the panel's own
  background session does not count). A key pressed while the falling tune plays
  calls it off. At about ten seconds the hardware restarts the phone.
  While the camera driver (`spectra_camera`) is loaded, that is from the first photo
  to the next restart, the phone stays awake as well: the driver has no code for
  sleep. For a trial, the words `on camera` in `/etc/phone-buttons/sleep` let it
  sleep all the same.
  A real sleep was tried on the phone, woken by the alarm and by holding power. With
  the camera driver loaded it was tried too, by the alarm and by the key.
- **The slider on the side** chooses the power mode, if `phone-mode` (see
  `mode/`) is installed: top economical, middle balanced, bottom performance, and
  one, two or three short buzzes. A long one after them: performance waits for a
  charger. A start does not read it. A move made while the phone was falling asleep
  or asleep is applied afterwards.
- **A lamp left lit** by a camera program that died is switched off, at the start of
  the service and when the camera program ends, if nobody holds the camera. A lamp
  lit by hand stays.

The sounds are computed at the start, there are no sound files. Three sets:
`flute`, `breath` and `drop`.

```sh
phone-buttons themes          # list them
phone-buttons theme breath    # choose one
phone-buttons play breath     # hear a few of its sounds
phone-buttons prepare off     # the picture begins right after the press
phone-buttons stay on         # the camera stays open after a picture, ready for the next
phone-buttons sleep on        # holding power puts the phone to sleep
phone-buttons sounds DIR      # only write the WAV files
```

The panel has the same settings on its System page, except `stay` and `sleep`.

## What sounds and buzzes on each event

The signals above are what you get without settings. Each event can be given another
sound or buzz, or none:

```sh
phone-buttons signals                        # the events, what they do now, what there is to choose from
phone-buttons signal pressed sound level07   # a note when a press for a picture is taken
phone-buttons signal taken buzz -            # no buzz when the frames are in
phone-buttons try ready                      # give that event's signal once
```

The events: `open`, `pressed`, `shutter`, `taken`, `ready`, `failed`, `busy`, `close`,
`volume`, `charge`, `mode`, `plugged`, `unplugged` (a charger comes or goes, silent
by default), `sleep`, `wake`, `awake` (cannot fall asleep). The settings are lines in
`/etc/phone-buttons/signals` and take hold at once.

Some things are not offered. `shutter` has no buzz, it would blur the frames, and
`pressed` has none, the camera would take it for a shaking hand. The volume notes,
the charge report and the slider's buzzes are counted, so they are on or off as a
whole. The buzzes of holding power for sleep stay. `try` refuses while the camera
is open or shooting.

## The camera is not included

Pictures come from `/opt/phone-camera/photo.sh`, a program of your own. Without it
the volume keys work and opening the camera ends with three buzzes. It is started
with `WAIT=1`, and with `QUICK=1` when `prepare` is off. They talk through files
in `/run/a11/data/photo`:

    f.ready     from the camera: it can shoot at once
    f.go        to the camera: take the picture
    f.stop      to the camera: leave without one
    f.shutter   from the camera: the exposure begins
    f.taken     from the camera: the last frame is in

It prints `photo FILE` at the end, or `error: REASON`. With `STAY=1` it goes on
to the next picture by itself: it removes `f.go` when it gets ready again, prints
a line for every picture, and `f.full` says that the pictures still being
developed leave no room for another. A press that comes before it is ready is kept.

It holds a lock on `/run/phone-photo.lock` while it works, and answers `error: a
picture is being taken already` when somebody else has it. A program that uses the
lamp makes `/run/a11/data/lamp-lit` before it lights it and removes it after.

## Install

```sh
rustup target add aarch64-unknown-linux-musl
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --release --target aarch64-unknown-linux-musl
```

Copy the program to `/usr/local/bin/phone-buttons` and the unit to
`/etc/systemd/system/`, then `systemctl enable --now phone-buttons`.

It takes the keys for itself, so the phone's shell no longer sees them. The names
of the keys, of the motor and of the sound outputs are those of the OnePlus 6T,
and the sound server must be PulseAudio of the user with uid 10000. Where the power
key or the volume keys are not found within a minute it takes neither, says so and
leaves with code 78, after which the unit does not start it again.
