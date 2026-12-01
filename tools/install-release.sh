#!/usr/bin/env bash
set -euo pipefail

repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"

install -d -m 0755 /usr/local/bin /usr/local/share/blueman-rs/profiles
install -m 0755 "$repo_dir/target/release/blueman-rs" /usr/local/bin/blueman-applet
install -m 0755 "$repo_dir/target/release/blueman-rs-profilec" /usr/local/bin/blueman-rs-profilec
python3 "$repo_dir/tools/install-profiles.py" "$repo_dir/profiles" /usr/local/share/blueman-rs/profiles
