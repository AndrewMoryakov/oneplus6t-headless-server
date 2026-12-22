#!/bin/sh
# NCM USB gadget, so a phone without a screen is reachable over the cable
CFG=/sys/kernel/config
mountpoint -q $CFG 2>/dev/null || mount -t configfs none $CFG || true
G=$CFG/usb_gadget/pmos
[ -d "$G" ] || mkdir -p "$G"
cd "$G" || exit 1
echo 0x18d1 > idVendor 2>/dev/null || true
echo 0xd001 > idProduct 2>/dev/null || true
mkdir -p strings/0x409 2>/dev/null || true
echo postmarketOS > strings/0x409/manufacturer 2>/dev/null || true
echo "pmOS server" > strings/0x409/product 2>/dev/null || true
mkdir -p configs/b.1/strings/0x409 2>/dev/null || true
echo NCM > configs/b.1/strings/0x409/configuration 2>/dev/null || true
mkdir -p functions/ncm.usb0 2>/dev/null || true
[ -e configs/b.1/ncm.usb0 ] || ln -s functions/ncm.usb0 configs/b.1/ncm.usb0 || true
UDC=$(ls /sys/class/udc/ 2>/dev/null | head -1)
if [ -n "$UDC" ]; then echo "$UDC" > UDC 2>/dev/null || true; fi
sleep 2
ip link set usb0 up 2>/dev/null || true
ip addr add 172.16.42.1/24 dev usb0 2>/dev/null || true
exit 0
