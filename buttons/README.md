# phone-buttons

Camera and volume on the keys of a phone without a screen. One program in Rust
without dependencies, it runs on the phone as root.

- **Power twice** opens the camera, again closes it. Two minutes without a picture
  close it too.
- **A volume key** takes a picture while the camera is open. The motor buzzes when
  the last frame is in and the phone may move again.
- **Volume keys** otherwise set the speaker: 12 levels, each with its own note,
  and a short buzz for silence.

The sounds are computed at the start, there are no sound files. Three sets:
`flute`, `breath` and `drop`.

```sh
phone-buttons themes          # list them
phone-buttons theme breath    # choose one
phone-buttons play breath     # hear a few of its sounds
phone-buttons prepare off     # the picture begins right after the press
phone-buttons sounds DIR      # only write the WAV files
```

The panel has the same settings on its System page.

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

It prints `photo FILE` at the end, or `error: REASON`.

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
and the sound server must be PulseAudio of the user with uid 10000.
