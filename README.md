# OnePlus 6T as a headless server

My OnePlus 6T (`fajita`) has a dead screen. It now runs postmarketOS v26.06 and I
use it as a small Linux server over USB and Wi-Fi. This repository holds only my
own configuration and programs: a setup script and a few services. No OS sources,
images or firmware.

What you get on top of the stock `sxmo-de-sway` image:

- SSH enabled, with your public key
- network over the USB cable, the phone is `172.16.42.1`
- a sound played three times after boot (`boot-beep`, the ALSA test sample),
  so you know it is up without a screen
- no auto-suspend
- the `hexagonrpcd` services masked, I have not checked what that does to the
  sensors, and `q6voiced`, so no voice calls
- `81voltd`, `mmsd-tng` and `vvmd` masked: calls over LTE, picture messages and
  visual voicemail, see [Before a SIM goes in](#before-a-sim-goes-in)
- incoming connections from the mobile network dropped: its interface is not
  called `wwan*` here, so the stock rule would leave SSH open. ModemManager sees
  the modem; mobile data itself is not tried yet
- Wi-Fi still works, the three services it needs are left on
- `NAME.local` finds the phone on Wi-Fi when its address changes: the firewall
  lets mDNS in there (`NAME` is the phone's host name)
- the journal is held to 500 MB

## Web panel

[`panel/`](panel/) is a web page for watching and configuring the phone from
another device over SSH.

## Keys and self-restart

Five programs for the phone itself, installed by hand, `apply.sh` does not touch
them:

- [`buttons/`](buttons/): camera and volume on the phone's keys, with sounds
- [`mode/`](mode/): three power modes: economical, balanced, performance
- [`parts/`](parts/): USB, touch, Bluetooth and NFC switched off until they are wanted
- [`guard/`](guard/): restarts the phone when its disk or its radio hangs
- [`power/`](power/): notes what the phone was doing while the battery went down

## Prepare the image

You need a Linux machine with `simg2img`, `img2simg`, `fastboot` and root.

Download the rootfs, the boot image and their `.sha256` files from
<https://images.nura.eco/bpo/v26.06/oneplus-fajita/sxmo-de-sway/20261211-0806/>.

```sh
sha256sum -c *.sha256
xz -d *.img.xz
simg2img 20261211-0806-nura-v26.06-sxmo-de-sway-oneplus-fajita.img raw.img

loop=$(sudo losetup -f --show -P --sector-size 4096 raw.img)
mkdir mnt
sudo mount "${loop}p2" mnt
sudo ./apply.sh --root mnt --key ~/.ssh/id_ed25519.pub
sudo umount mnt
sudo losetup -d "$loop"

img2simg raw.img headless.img
```

`--sector-size 4096` matters: without it the image appears to have no partitions.

## Flash

The bootloader must be unlocked. **This erases everything on the phone.** Charge
it from a wall charger first.

```sh
fastboot flash boot 20261211-0806-nura-v26.06-sxmo-de-sway-oneplus-fajita-boot.img
fastboot flash userdata headless.img
fastboot erase dtbo
fastboot reboot
```

- `erase dtbo` is required. The Android overlays break the mainline device tree.
  After that `fastboot boot` no longer works, you can only flash partitions.
- Flash the sparse image, not `raw.img`. A raw file over 2 GiB was truncated
  while `fastboot` reported success.
- If the bootloader gives up after failed boots, run `fastboot set_active a`.

To get back into fastboot without a screen: unplug the cable, hold Power for
60 s, add both volume keys, plug the cable in while holding all three, wait 10 s,
release.

## First login

```sh
ssh user@172.16.42.1
```

If your computer gets no address on the new network interface, give it
`172.16.42.2/24`. From WSL2 the connection hung for me, Windows `ssh.exe` worked.

The prebuilt image has a well known default password and accepts password login
over SSH. Change it with `passwd` before the phone joins a network.

## Wi-Fi

```sh
sudo nmcli --ask device wifi connect "MY-SSID"
```

The adapter gets a random MAC on every boot. For a stable address pin one:

```sh
sudo nmcli connection modify "MY-SSID" wifi.cloned-mac-address 02:00:00:00:00:01
```

## Checking a running phone

Copy the repository to the phone and run `./apply.sh --check`. It changes
nothing and prints what differs.

On a phone set up earlier, the firewall and journal files can be put in place
by hand, from the copy of the repository:

```sh
sudo install -m 644 rootfs/etc/nftables.d/03_mdns.nft /etc/nftables.d/
sudo nft -c -f /etc/nftables.nft && sudo systemctl reload nftables
sudo install -D -m 644 rootfs/etc/systemd/journald.conf.d/50-size.conf /etc/systemd/journald.conf.d/50-size.conf
sudo systemctl restart systemd-journald   # the oldest entries above 500 MB go
```

## Before a SIM goes in

Three services of the image are for a phone that somebody holds.

- `81voltd`: when the modem asks, it connects the operator's `ims` network for
  calls over LTE. That is mobile data, and nobody has to ask for it.
- `mmsd-tng` (picture messages) and `vvmd` (visual voicemail) run in the user's
  session. Two things start them, the user's systemd and sxmo through `superd`, and
  both have to be told. Going by their sources neither connects mobile data itself:
  `mmsd-tng` uses a connection that is already there, and deletes from the modem
  the SMS that announced a picture message; `vvmd` is off until switched on.

On a running phone, before the SIM is inserted (`81voltd` leaves a connection it
made standing when stopped, so otherwise restart the phone afterwards):

```sh
sudo systemctl mask --now 81voltd
sudo install -D -m 644 -t /etc/superd/services rootfs/etc/superd/services/*.service
sudo systemctl --global mask mmsd-tng vvmd
sudo killall mmsdtng vvmd   # the next start of the session takes the stand-ins
pgrep -af '81voltd|mmsdtng|vvmd'   # prints nothing, also after a restart
```

To bring them back (`apply.sh` would stop them again):

```sh
sudo systemctl unmask 81voltd && sudo systemctl start 81voltd
sudo rm /etc/superd/services/mmsd-tng.service /etc/superd/services/vvmd.service
sudo systemctl --global unmask mmsd-tng vvmd && sudo reboot
```

Calls over LTE need `81voltd`. If text messages do not arrive with your
operator, bring it back and try again.

## Things that cost me time

- **No `wlan0` at all, and no error.** The Wi-Fi firmware runs inside the modem
  DSP. `rmtfs`, `tqftpserv` and `pd-mapper` must be running.
- **Every disk write hangs while SSH still answers.** In kernel 7.1.0-rc1 the
  clock scaling of the storage deadlocks with its exception handler.
  `rootfs/etc/tmpfiles.d/50-ufs-no-clock-scaling.conf` switches the scaling off,
  the script installs it.
- **A kernel upgrade writes the boot partition by itself.** The device package
  sets `deviceinfo_flash_kernel_on_update="true"`, and modules built for the old
  kernel are gone after it. With a dead screen the way back is fastboot. I keep
  the kernel where it is: `deviceinfo_flash_kernel_on_update="false"` in
  `/etc/deviceinfo`, and the installed version in `/etc/apk/world`, as in
  `linux-postmarketos-qcom-sdm845=7.1_rc1-r0`. The script does not do this.
- **`ath10k` errors with code -108.** I saw them after stopping the modem. The
  chip was fine.
- **The phone vanishes about 2.5 minutes after boot.** That is sxmo
  auto-suspend, not a crash. The script creates `~/.cache/sxmo/sxmo.nosuspend`.
  It lives in the cache, so clearing the cache brings suspend back.
- **Unexplained:** a few early drops into Qualcomm EDL mode (USB `05c6:900e`).
  A 15 to 20 s press on Power got out of it.
- A phone that never sleeps and never leaves the charger deserves an occasional
  look at its battery.

## What is tested

- The files in `rootfs/` are the ones running on my phone, apart from comment
  lines, and `apply.sh --check` passed there. `03_mdns.nft`, `50-size.conf`
  and the masking of `81voltd`, `mmsd-tng` and `vvmd` were put there later by
  hand, and none of the three services runs. The commands above were not run as
  written, and none of this has met a SIM card.
- On a copy of the official `20261211-0806` image `apply.sh --check` reported the
  missing pieces, `apply.sh --root` added them, a second check passed and a second
  run changed nothing.
- An image built by this script has **not** been flashed yet.
- Applying to a running phone (`sudo ./apply.sh` without `--root`) was not run.
- I did not verify that the boot sound is audible.
- The two `nmcli` commands were not run as written here.
