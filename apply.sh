#!/bin/sh
# Turns the postmarketOS image for the OnePlus 6T into a headless SSH server.
#
#   sudo ./apply.sh --root mnt --key id_ed25519.pub   mounted image, before flashing
#   sudo ./apply.sh                                   running phone, then reboot
#   ./apply.sh --check [--root mnt]                   report differences, change nothing
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=
key=
check=0
user=user

while [ $# -gt 0 ]; do
    case $1 in
        --root) root=${2:?--root needs a directory}; shift 2 ;;
        --key) key=${2:?--key needs a public key file}; shift 2 ;;
        --user) user=${2:?--user needs a name}; shift 2 ;;
        --check) check=1; shift ;;
        -h|--help) sed -n '2,6p' "$0"; exit 0 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done
root=${root%/}

die() { echo "apply.sh: $*" >&2; exit 1; }

# Masking services on the wrong machine would break it.
grep -qx 'device-oneplus-fajita' "$root/etc/apk/world" 2>/dev/null ||
    die "${root:-/} is not a postmarketOS OnePlus 6T system"

files="usr/local/bin/usb-ncm-setup.sh usr/local/bin/boot-beep.sh
etc/systemd/system/usb-ncm.service etc/systemd/system/boot-beep.service
etc/nftables.d/02_mobile.nft
etc/tmpfiles.d/50-ufs-no-clock-scaling.conf"
own_units="usb-ncm boot-beep"
# rmtfs, tqftpserv and pd-mapper are what Wi-Fi needs, keep them on.
system_units="sshd rmtfs tqftpserv pd-mapper"
masked_units="hexagonrpcd-adsp-rootpd hexagonrpcd-adsp-sensorspd hexagonrpcd-sdsp
q6voiced"

units=$root/etc/systemd/system
wants=$units/multi-user.target.wants
home=$root/home/$user
nosuspend=$home/.cache/sxmo/sxmo.nosuspend

if [ "$check" = 1 ]; then
    diffs=0
    report() {
        if [ "$1" = 0 ]; then echo "ok    $2"; else echo "DIFF  $2"; diffs=1; fi
    }
    is() { if "$@"; then echo 0; else echo 1; fi; }
    # comments may differ, everything else must match
    code() { sed '/^#[^!]/d; /^#$/d' "$1"; }
    same() { [ -f "$2" ] && [ "$(code "$1")" = "$(code "$2")" ]; }

    for f in $files; do
        report "$(is same "$here/rootfs/$f" "$root/$f")" "file /$f"
    done
    for u in $own_units $system_units; do
        report "$(is test -L "$wants/$u.service")" "enabled $u"
    done
    for u in $masked_units; do
        report "$(is test "$(readlink "$units/$u.service" || true)" = /dev/null)" "masked $u"
    done
    report "$(is test -s "$home/.ssh/authorized_keys")" "ssh key for $user"
    report "$(is test -e "$nosuspend")" "auto-suspend off"
    exit "$diffs"
fi

[ "$(id -u)" = 0 ] || die "run as root"

uid=$(awk -F: -v u="$user" '$1 == u { print $3 }' "$root/etc/passwd")
gid=$(awk -F: -v u="$user" '$1 == u { print $4 }' "$root/etc/passwd")
[ -n "$uid" ] || die "no user '$user' in $root/etc/passwd"

if [ -n "$key" ]; then
    grep -q 'PRIVATE KEY' "$key" && die "$key is a private key, pass the .pub file"
    grep -qE '^(ssh-|ecdsa-|sk-)' "$key" || die "$key does not look like a public key"
fi

# Stop before changing anything if the image lacks a unit we rely on.
for u in $system_units; do
    [ -f "$root/usr/lib/systemd/system/$u.service" ] || die "unit $u is missing"
done
for u in $masked_units; do
    if [ -f "$units/$u.service" ] && [ ! -L "$units/$u.service" ]; then
        die "$units/$u.service is a local unit file, not masking over it"
    fi
done

for f in $files; do
    case $f in *.sh) mode=755 ;; *) mode=644 ;; esac
    install -D -m "$mode" "$here/rootfs/$f" "$root/$f"
done

mkdir -p "$wants"
for u in $own_units; do
    ln -sfn "/etc/systemd/system/$u.service" "$wants/$u.service"
done
for u in $system_units; do
    # an earlier mask would win over the enable link
    [ "$(readlink "$units/$u.service" || true)" != /dev/null ] || rm "$units/$u.service"
    ln -sfn "/usr/lib/systemd/system/$u.service" "$wants/$u.service"
done
for u in $masked_units; do
    ln -sfn /dev/null "$units/$u.service"
done

own_dir() {
    [ -d "$1" ] && return 0
    mkdir "$1"
    chown "$uid:$gid" "$1"
}

if [ -n "$key" ]; then
    own_dir "$home/.ssh"
    chmod 700 "$home/.ssh"
    auth=$home/.ssh/authorized_keys
    touch "$auth"
    # a missing final newline would glue the new key to the old one
    [ -z "$(tail -c 1 "$auth")" ] || echo >> "$auth"
    grep -qxF "$(head -n 1 "$key")" "$auth" || head -n 1 "$key" >> "$auth"
    chown "$uid:$gid" "$auth"
    chmod 600 "$auth"
fi

# sxmo suspends an idle phone after a couple of minutes unless this file exists.
own_dir "$home/.cache"
own_dir "$home/.cache/sxmo"
touch "$nosuspend"
chown "$uid:$gid" "$nosuspend"

echo "done. $([ -n "$root" ] && echo "unmount the image and flash it" || echo "reboot the phone")"
