#!/usr/bin/env bash
set -euo pipefail

repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"

install -d -m 0755 /usr/local/bin /usr/local/share/blueman-rs/profiles
install -m 0755 "$repo_dir/target/release/blueman-rs" /usr/local/bin/blueman-applet
# The applet now owns the tray; remove the former standalone tray executable.
rm -f /usr/local/bin/blueman-tray /usr/local/bin/blueman-rs-airdrop /usr/local/bin/bluetray-airdrop /usr/local/bin/bluetray-profilec
install -m 0755 "$repo_dir/target/release/blueman-rs-profilec" /usr/local/bin/blueman-rs-profilec
python3 "$repo_dir/tools/install-profiles.py" "$repo_dir/profiles" /usr/local/share/blueman-rs/profiles

install -d -m 0755 /usr/local/share/dbus-1/system-services /usr/share/dbus-1/system.d /usr/share/polkit-1/actions /etc/systemd/system /etc/NetworkManager/conf.d /etc/systemd/network
install -m 0755 "$repo_dir/target/release/airdrop-radio" /usr/local/bin/
install -m 0644 "$repo_dir/packaging/airdrop-radio.service" /etc/systemd/system/
install -m 0644 "$repo_dir/packaging/org.blueman.AirDropRadio.service" /usr/local/share/dbus-1/system-services/
install -m 0644 "$repo_dir/packaging/org.blueman.AirDropRadio.conf" /usr/share/dbus-1/system.d/
install -m 0644 "$repo_dir/packaging/org.blueman.AirDropRadio.policy" /usr/share/polkit-1/actions/
install -m 0644 "$repo_dir/packaging/90-blueman-rs-unmanaged.conf" /etc/NetworkManager/conf.d/
if command -v nmcli >/dev/null && systemctl is-active --quiet NetworkManager.service; then
    nmcli general reload conf
fi
install -m 0644 "$repo_dir/packaging/10-blueman-rs-awdl0.link" /etc/systemd/network/
install -d -m 0755 /etc/polkit-1/rules.d
install -m 0644 "$repo_dir/packaging/49-airdrop-radio.rules" /etc/polkit-1/rules.d/
# Remove the earlier service name after stopping it so it releases any radio lease.
if systemctl is-active --quiet blueman-rs-airdrop-radio.service; then
    systemctl stop blueman-rs-airdrop-radio.service
fi
rm -f /etc/systemd/system/blueman-rs-airdrop-radio.service /usr/local/libexec/blueman-rs-airdrop-radio
systemctl daemon-reload
