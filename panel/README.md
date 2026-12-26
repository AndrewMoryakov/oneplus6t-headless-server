# Phone panel

A web page for watching and configuring the headless phone from any other
device. The page is in Russian or English, light or dark, and works on a small
screen.

- **Overview**: a schematic of the phone's insides coloured by temperature,
  load, memory, network, Wi-Fi signal, and what needs attention
- **Hardware**: switches for USB, touch, Bluetooth and NFC (with [phone-parts](../parts)),
  cores, temperature sensors, battery and charger, coprocessors,
  flash LEDs and backlight
- **Battery**: charge and power over hours or days from the phone's own
  records, how long it has been off the charger, time left when there is enough
  to judge by, the level at which the phone powers itself off. With
  [`phone-power`](../power/) on the phone also the draw over time beside what was
  on (sleep, camera, lamp, Wi-Fi, parts, busiest programs) and where the charge
  went
- **Camera**: take a photo with a program you put on the phone yourself,
  `/opt/phone-camera/photo.sh`. It saves one JPEG into `photos/` beside it and ends
  with a line `photo FILE` or `error: REASON`. A file `ways` beside it (`ID LABEL`
  per line) adds a button for each other way it can shoot. A program that can light up the
  dark keeps a file `lamp` there with `off`, `focus` (the lamp shines while the
  lens looks) or `picture` (to the end of the picture); the page then offers the
  choice. The same with a file `mode` (`plain`, `sabre`, `hdr` for a very
  bright window or lamp, or `mixed` for a few longer frames): the program follows it when it is started without
  a way, as the phone's keys start it. No camera program is included here.
  The photos are a grid by day, newest first, and a click opens one over the whole
  window: the others by arrows or swipe, actual size, download, delete. Pictures
  taken with the phone's keys turn up by themselves. The grid loads small pictures
  only (long side 480 px), which the phone makes once, one at a time, when they are
  first looked at
- **Phone keys** (on the System page), for the camera and volume keys served by `phone-buttons`
  (see `buttons/`): choose and hear a set of sounds, choose what sounds and buzzes on
  each event (with a button to try it), and let the camera get ready before the press
  instead of after it
- **Network**: interfaces, Wi-Fi scan, join and forget, listening ports
- **Mobile network**: what the SIM is doing (none, PIN, PUK, searching, home,
  roaming, refused), operator, signal, address and traffic, and whether the
  phone goes out over Wi-Fi or the SIM. Settings of the NetworkManager profile
  `mobile`: off, a reserve for when Wi-Fi is gone, or always first; roaming;
  APN, user and password; network type, SIM slot, radio, PIN. IMEI, ICCID,
  IMSI and the number are shown only on request
- **SSH**: sign-in settings, authorized keys, who is connected, sign-in history,
  the phone user's password
- **Services, processes, logs**
- **My programs**: your own commands started at boot, every few minutes or at
  set times, with their log, and firewall ports opened for them
- **Console**: run a command on the phone and read its output, as the user or root
- **Kernel**: CPU and GPU governors, frequency limits, I/O scheduler, sysctl,
  modules, and a list of what was saved across reboots
- **System**: host name, time zone, auto-suspend, graphical shell, packages,
  reboot, the panel PIN, the package mirror
- **Power mode** (System page, live, also after a move of the slider): economical,
  balanced or performance, if
  `phone-mode` is installed (see `mode/`)
- **Notices**: the panel checks the phone in the background and notes a low
  battery, heat, a phone that stopped answering, failed services and a locked
  panel
- **Find the phone**: a sound, and a blinking flash when admin rights are open

## How it works

`phone-panel` runs on your own machine and serves the page. It is one program
with the page and the phone-side agent inside it. It opens an SSH connection to
the phone, puts the agent there if it is missing or different, and talks to it
over that connection. No service is installed on the phone and it opens no new
port.

The panel does keep a few files on the phone:

| Path | What |
|---|---|
| `~/.cache/phone-panel/` | the agent |
| `~/.cache/phone-panel/thumbs/` | small copies of your photos for the grid, readable by you only; one per photo listed (200 at most), gone with its photo |
| `/run/phone-panel/` | the copy run as root, writable by root only, gone after a reboot |
| `~/.config/phone-panel/` | the PIN hash, the lock and `set-pin` |
| `/etc/ssh/sshd_config.d/10-phone-panel.conf` | SSH settings changed on the page |
| `/etc/nftables.d/60_phone_panel.nft` | ports opened on the page |
| `/etc/systemd/system/phone-panel-app-*` and `/etc/phone-panel/apps/` | your own programs |
| `/etc/apk/repositories.panel-orig` | the repository list from before a mirror change |
| `/var/lib/phone-panel/` | what is needed to undo an unconfirmed change, for a mobile one a copy of the `mobile` profile |
| `/etc/systemd/system/phone-panel-*-boot.service` | undoes it at boot if the phone restarted first |
| `90-phone-panel.conf` files | kernel settings saved across reboots |

The phone side expects what postmarketOS with systemd already has: `sh`,
`sha256sum`, `head`, `nmcli`, `journalctl`, `nft`, `apk` and `sudo`. It does not
need Python.

## Build it

With Rust installed, on an x86_64 Linux machine for an aarch64 phone:

```sh
rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
./build.sh
```

The result is `target/x86_64-unknown-linux-musl/release/phone-panel`, a static
program. No cross compiler is needed. `PHONE_TARGET` and `HOST_TARGET` choose
other architectures.

The tests need the agent built first:

```sh
AGENT_BIN=$PWD/target/aarch64-unknown-linux-musl/release/phone-panel-agent cargo test
```

## Run it

```sh
cp config.example.json config.json      # edit the address and the key path
ssh-keygen -t ed25519 -f ~/.ssh/phone-panel -N ''
ssh-copy-id -i ~/.ssh/phone-panel.pub user@172.16.42.1
./target/x86_64-unknown-linux-musl/release/phone-panel --config config.json
```

Open <http://127.0.0.1:8622/>. The page says that no PIN is set yet. Set one on
the phone:

```sh
ssh -t user@172.16.42.1 .config/phone-panel/set-pin
```

## Keep it running

`phone-panel.service` expects the program and its config in `~/phone-panel/`.
From this folder, after building and after `config.json` is written:

```sh
mkdir -p ~/phone-panel ~/.config/systemd/user
install -m 755 target/x86_64-unknown-linux-musl/release/phone-panel ~/phone-panel/
install -m 600 config.json ~/phone-panel/
cp phone-panel.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now phone-panel
loginctl enable-linger      # start without a login
```

Stop a panel started by hand first, the port can be served only once. A
`first-pin` file, if there is one, belongs in `~/phone-panel/` too. After a new
build, repeat the first `install` and run `systemctl --user restart phone-panel`.

## The PIN and the lock

The page asks for a PIN of exactly 8 characters, of any kind.

Whoever installs the panel for someone else can set a throwaway PIN and leave it
in a `first-pin` file, mode 600, next to the config file. The panel never serves that
file and deletes it when the PIN is changed on the page.

- Three wrong entries lock the panel for everyone, including tabs that are
  already signed in. Restarting the panel does not lift the lock.
- The lock is lifted only on the phone. Sign in over SSH with the password or a
  key, then run `rm ~/.config/phone-panel/locked`.
- A forgotten PIN is replaced by running `set-pin` again, as above. It also
  lifts the lock.
- A signed-in tab stays signed in for 2 idle hours, 24 hours at most.
- Anyone who can open the page can lock it by guessing wrong three times.
- The lock guards the panel, not the phone. Whoever knows the phone user's
  password or holds its key can lift it, so change a factory password.

## Settings

| Key | Meaning |
|---|---|
| `targets` | where to find the phone, tried in order; each has `name`, `host`, optionally `ssh_options` |
| `identity`, `known_hosts`, `ssh_options`, `ssh` | passed to the SSH client |
| `listen`, `port` | where the page is served |
| `auth` | `pin` (the default), or `none`, which is accepted only on localhost |
| `names` | host names or addresses under which you open the page |
| `notify` | background checks: `enabled`, `every` (seconds, 60), `battery_low` (percent, 20), `hot` (°C, 70), `unreachable_after` (missed checks, 3) |

## Notices

Notices appear on the overview page and in the panel's log. Sending them
elsewhere is not written yet: a destination is added by implementing `Notifier`
in `server/src/watch.rs`.

The checks keep one SSH connection to the phone open. A phone that is allowed to
suspend will not do so while it is open; set `notify.enabled` to `false` if that
matters.

A phone that stops answering cannot be signed in to either, since it keeps the
PIN. A browser already signed in sees the notice, others see it once the phone
is back.

## Opening it from other devices

Set `listen` to an address of the machine and put that address and any DNS name
in `names`. The panel speaks plain HTTP, and the PIN and the phone's sudo
password pass through it, so listen only on a VPN address (WireGuard, for
example) or behind a proxy that adds TLS.

## What guards the phone

The screen is dead, so losing the network means pressing buttons or reflashing.

- Reading needs only the PIN. Most changes also ask for the phone's sudo
  password; it is kept only in memory and the rights close after 10 idle
  minutes. Everything that decides who can get in (SSH settings, keys,
  sessions, the password) and the console always ask for it. Wi-Fi (join,
  forget, off) and the auto-suspend switch need only the PIN, because the phone
  lets its own user do those.
- The admin rights belong to the sign-in that typed the password, in practice
  one browser tab. Only changes count against the 10 idle minutes: a page that
  stays open and reads does not keep the rights. Another sign-in is asked for
  the password itself and, once it is accepted, takes them over. Signing out or
  "lock" closes your own; a locked panel closes them for everyone. With `auth`
  set to `none` there are no sign-ins and the rights are simply the panel's.
- After 5 wrong sudo passwords in a row the panel tries no more for 10 minutes.
  Restarting the panel forgets the count.
- A change to the SSH settings or an opened port is applied and then undone by
  the phone itself after 90 seconds, or at the next boot, unless you press
  "Keep". Pressing it first makes the panel sign in over a new connection.
  Check your own way in before you press it.
- Firewall rules written by the panel only let something in. It never writes a
  rule that blocks, and closes only ports it opened itself.
- A program added on the page runs as the phone's user unless you choose root.
  Its command is not written to the panel's log.
- A mobile change that could cut the way to the phone (always first, radio off,
  another SIM slot, any change while the SIM is the only way out) is undone
  after 90 seconds unless kept, the same way. NetworkManager is not restarted
  and the Wi-Fi profile is not touched. Nothing of the modem but its radio, card
  and network type is changed, since the Wi-Fi firmware runs beside it.
- A SIM PIN is sent to the card and not kept: after a reboot it is asked for
  again. With one try left the page asks before sending.
- The panel does not change the SSH port and does not turn key sign-in off. It
  refuses to remove the key it signs in with or to close its own connection.
- Sign-ins, wrong PINs, admin unlocks and changes are written to the panel's log
  with the address and browser they came from. A change that was tried and went
  wrong is there too, marked "failed", "link lost" or "no answer in time", without
  the error's text. PINs, passwords and console commands are not logged.
- Stopping what keeps the phone reachable (SSH, the USB network, NetworkManager,
  the Wi-Fi helpers) requires typing its name, also when one of its processes is
  ended on the Processes page.
- The console stops a command after 60 seconds. Installing and removing packages
  is never stopped half-way: it runs as a system unit of its own, so it goes on
  when the link drops or the panel restarts. One such change at a time, and no
  restart from the panel meanwhile. `/var/log/apk.log` has the outcome.
  Switching the package mirror runs the same way, and puts the old list back by
  itself if the new one does not work out.
- A photo taken from the page runs in a unit of its own too, so it is finished
  even if the rights are closed or the panel restarts meanwhile. Its unit is
  stopped after 220 seconds.
- Removing a package first shows everything that goes with it, and is refused if
  that includes what the phone needs to start or to stay on the network. Such a
  package is not installed from the page either: asking `apk` for it by name
  drops the version it is held at.
- Kernel changes last until reboot unless you tick "Keep after reboot". Saved
  lines go to `90-phone-panel.conf` files and can be removed from the page.
  While the economical or performance power mode is at work, the processor's
  governor and frequency limits and the boost of real-time threads are not
  changed from the page: the mode would overwrite them. Choose balanced first.

## What is tested

The Rust panel was run against a real phone over Wi-Fi, on postmarketOS v26.06,
and not yet over USB:

- unit tests for the parts that need no phone;
- the PIN: three wrong entries, the right PIN refused while locked, the lock
  surviving a panel restart, lifting it over SSH, changing the PIN;
- SSH settings: the automatic undo after 90 seconds, keeping, reverting,
  restoring the defaults, the boot unit that undoes a waiting change;
- adding and removing a key, disconnecting a session, the console, finding the
  phone, setting the password (to its old value);
- sysctl and governor changes with saving and forgetting, LEDs, loading,
  unloading and blocking a module, a service restart;
- a program kept running and one on a timer, running as the phone's user;
- opening a port and reaching it from another machine, the automatic undo,
  keeping, reverting, the boot unit, closing;
- switching the package mirror, a mirror that does not answer, restoring;
- that your programs, opened ports and the repository list stay readable
  without admin rights, right after the agent is uploaded anew;
- the low battery and phone-gone notices;
- the pages in headless Firefox at desktop width, the battery and program
  pages at phone width too.

The mobile page has not been used with a SIM card. Its reading of `mmcli` is
tested on a real answer without a card and on made-up ones; that of `nmcli` and
the routes on made-up ones only. No change it makes has been run on a phone.

Known not to work: with the screen off, the kernel refused a new value for the
screen backlight.

Tried on the phone since: a wrong and the right sudo password, reading that does
not renew the admin rights, adding and removing a key as root. Only in tests, with
a stand-in for the phone: the admin rights staying with one sign-in and the pause
after wrong sudo passwords. Tried with a stand-in program called `apk`: a change
longer than the limit. A real `apk add` went on after the panel was killed. One small package was
installed and removed. The
refusals to remove vital packages were tried, nothing was removed. Not tried: undoing a change that failed to apply, and
restarting a kept program after a clean exit.

The photo grid and viewer were run in headless Firefox against a made-up phone and
against a real one with 65 photos: about 0.7 s for a small picture the first time.
Swiping with a finger has not been tried on a real touch screen.

Not tested: USB, anything across a real reboot, reboot and power off, a program
run as root or on a calendar time actually firing, joining or forgetting a Wi-Fi
network, turning Wi-Fi off, upgrading the whole system, a photo from the page in
its own unit, a mirror switch inside the package unit (the list above was run
with the earlier way), switching the
graphical shell off, turning password sign-in off (only the refusal without
typed confirmation). The phone has not been run down to the level where it
powers itself off.
