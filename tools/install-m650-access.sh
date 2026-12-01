#!/bin/sh
# Allow the active local desktop user to query supported Logitech Bluetooth mice.
set -eu
if [ "$(id -u)" -ne 0 ]; then
    echo "Run this script with sudo." >&2
    exit 1
fi
rule_tmp=$(mktemp)
trap 'rm -f "$rule_tmp"' EXIT HUP INT TERM
cat > "$rule_tmp" <<'RULE'
# Logitech Signature M650 over Bluetooth: active local seat user only.
SUBSYSTEM=="hidraw", KERNELS=="0005:046D:B02A.*", TAG+="uaccess"
# Logitech Pebble M350 over Bluetooth.
SUBSYSTEM=="hidraw", KERNELS=="0005:046D:B021.*", TAG+="uaccess"
RULE
install -d -m 0755 /etc/udev/rules.d
install -m 0644 "$rule_tmp" /etc/udev/rules.d/70-blueman-rs-m650.rules
udevadm control --reload-rules
udevadm trigger --action=change --subsystem-match=hidraw
udevadm settle
echo "Logitech mouse access configured. Select Refresh status in the mouse menu."
