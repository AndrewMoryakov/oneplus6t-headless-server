# Phone panel

A web page for watching and configuring the headless phone from any other
device. The page is in Russian or English, light or dark, and works on a small
screen.

- **Overview**: a schematic of the phone's insides coloured by temperature,
  load, memory, network, Wi-Fi signal, and what needs attention
- **Hardware**: cores, temperature sensors, battery and charger, coprocessors,
  flash LEDs and backlight
- **Network**: interfaces, Wi-Fi scan, join and forget, listening ports
- **SSH**: sign-in settings, authorized keys, who is connected, sign-in history,
  the phone user's password
- **Services, processes, logs**
- **Console**: run a command on the phone and read its output, as the user or root
- **Kernel**: CPU and GPU governors, frequency limits, I/O scheduler, sysctl,
  modules, and a list of what was saved across reboots
- **System**: host name, time zone, auto-suspend, graphical shell, packages,
  reboot, the panel PIN
- **Find the phone**: a sound, and a blinking flash when admin rights are open

## How it works

`panel.py` runs on your own machine and serves the page. It opens one SSH
connection to the phone, sends `agent.py` over it and runs it from memory. No
service is installed on the phone and it opens no new port. Both sides use only
the Python standard library.

The panel does keep a few files on the phone:

| Path | What |
|---|---|
| `~/.config/phone-panel/` | the PIN hash, the lock and `set-pin.py` |
| `/etc/ssh/sshd_config.d/10-phone-panel.conf` | SSH settings changed on the page |
| `/var/lib/phone-panel/` | what is needed to undo an unconfirmed SSH change |
| `/etc/systemd/system/phone-panel-ssh-boot.service` | undoes that change at boot if the phone restarted first |
| `90-phone-panel.conf` files | kernel settings saved across reboots |

The phone side expects what postmarketOS with systemd already has: `python3`,
`nmcli`, `journalctl`, `apk` and `sudo`.

## Run it

```sh
cp config.example.json config.json      # edit the address and the key path
ssh-keygen -t ed25519 -f ~/.ssh/phone-panel -N ''
ssh-copy-id -i ~/.ssh/phone-panel.pub user@172.16.42.1
python3 panel.py --config config.json
```

Open <http://127.0.0.1:8622/>. The page says that no PIN is set yet. Set one on
the phone:

```sh
ssh -t user@172.16.42.1 python3 .config/phone-panel/set-pin.py
```

## The PIN and the lock

The page asks for a PIN of exactly 8 characters, of any kind.

Whoever installs the panel for someone else can set a throwaway PIN and leave it
in a `first-pin` file, mode 600, next to `panel.py`. The panel never serves that
file and deletes it when the PIN is changed on the page.

- Three wrong entries lock the panel for everyone, including tabs that are
  already signed in. Restarting the panel does not lift the lock.
- The lock is lifted only on the phone. Sign in over SSH with the password or a
  key, then run `rm ~/.config/phone-panel/locked`.
- A forgotten PIN is replaced by running `set-pin.py` again, as above. It also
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

## Opening it from other devices

Set `listen` to an address of the machine and put that address and any DNS name
in `names`. The panel speaks plain HTTP, and the PIN and the phone's sudo
password pass through it, so listen only on a VPN address (WireGuard, for
example) or behind a proxy that adds TLS.

`phone-panel.service` is a systemd user unit that keeps it running.

## What guards the phone

The screen is dead, so losing the network means pressing buttons or reflashing.

- Reading needs only the PIN. Most changes also ask for the phone's sudo
  password; it is kept only in memory and the rights close after 10 idle
  minutes. Everything that decides who can get in (SSH settings, keys,
  sessions, the password) and the console always ask for it. Wi-Fi (join,
  forget, off) and the auto-suspend switch need only the PIN, because the phone
  lets its own user do those.
- A change to the SSH settings is applied and then undone by the phone itself
  after 90 seconds, or at the next boot, unless you press "Keep". Pressing it
  first makes the panel sign in over a new connection. Check your own way in before you press it.
- The panel does not change the SSH port and does not turn key sign-in off. It
  refuses to remove the key it signs in with or to close its own connection.
- Sign-ins, wrong PINs, admin unlocks and changes are written to the panel's log
  with the address and browser they came from. PINs, passwords and console
  commands are not logged.
- Stopping what keeps the phone reachable (SSH, the USB network, NetworkManager,
  the Wi-Fi helpers) requires typing its name.
- Kernel changes last until reboot unless you tick "Keep after reboot". Saved
  lines go to `90-phone-panel.conf` files and can be removed from the page.

## What is tested

Run against a real phone, over USB and over Wi-Fi, from headless Firefox at
desktop and phone width and over the API:

- reading the pages, unlocking and locking, a refused password, confirmation
  dialogs;
- the PIN: three wrong entries, the right PIN refused while locked, the lock
  surviving a panel restart, lifting it over SSH, changing the PIN;
- SSH settings: the automatic undo after 90 seconds, keeping, reverting and
  restoring the defaults;
- adding and removing a key, disconnecting a session, the console, finding the
  phone, setting the password (to its old value);
- sysctl and governor changes with saving and replaying the saved files, loading
  and unloading a module, time zone, backlight, a service restart, a Wi-Fi scan
  and the package upgrade check.

Updating the package index failed on the test phone with an I/O error from one
mirror, the same as `apk update` run by hand, so the button has not been seen to
succeed.

Not tested: turning password sign-in off (only the refusal without typed
confirmation), saved settings and SSH settings across a real reboot, a reboot
during an unconfirmed SSH change, reboot and power off, joining or forgetting a
Wi-Fi network, turning Wi-Fi off, installing and removing packages, switching
the graphical shell off, sending a signal to a process. Whether the sound is
loud enough to find the phone by ear has not been checked.
