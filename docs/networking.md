# Networking and AirDrop

[Feature overview](../README.md) · [Development](development.md) · [Device extensions](device-extensions.md) · [Networking and AirDrop](networking.md)

Run commands from the repository root.

Menu help text appears as hover tooltips in the native GTK tray menu. The SNI
DBusMenu backend exports the same text, prefixed with the item label, through
`accessible-desc` for assistive technology. Xfce's DBusMenu renderer does not
show these descriptions as hover tooltips.

## Bluetooth Internet sharing (PAN/NAP)

Enable the **Share Internet** checkbox in the main tray menu, immediately before
**Local Services…**. The **Networking** plugin must be enabled. This offers the computer's
Internet connection to paired devices that support the Bluetooth PANU client
role; clients connect to the host's NAP service (`0x1116`). Pairing and service
authorization continue through the existing BlueZ agent.

NetworkManager creates a private `btpan…` bridge with IPv4 `shared` configuration
for DHCP, DNS and NAT. It chooses the subnet and follows the host's default
uplink. IPv6 sharing is not implemented. NetworkManager and its shared-mode
DHCP/DNS dependency (normally `dnsmasq`, provided by `dnsmasq-base` on Ubuntu)
are required. Normal NetworkManager/BlueZ authorization applies; the applet does
not require running as root. Sharing status and setup errors appear in the checkbox tooltip. Toggle sharing
off and on to retry.

Bridge setup first adds an inactive, unsaved profile so NetworkManager creates
a software-device placeholder. Activation targets that bridge device explicitly;
the setup profile is deleted after activation and during failure cleanup. A
crash in this short setup window can leave an inactive in-memory profile until
NetworkManager restarts; it cannot auto-connect or share Internet access.
NAP is registered on powered adapters only after the shared connection becomes
active. All participating adapters use one bridge. Turning sharing off,
disabling Networking, losing the last powered adapter, or losing BlueZ removes
the NAP registrations and owned bridge. A NetworkManager failure also removes
NAP advertising. The profile is volatile and bound to the applet's D-Bus
lifetime, so process exit disconnects it and removes the temporary profile.
Client teardown is delegated to BlueZ's `NetworkServer1.Unregister`. BlueZ 5.72
has a session-tracking regression: incoming BNEP sessions are not added to the
server list that Unregister walks. Consequently, a BNEP interface can remain
after sharing is stopped, although the shared bridge, DHCP and NAT are removed.
blueman.rs does not force a whole-device Bluetooth disconnect to work around this.

The saved `org.blueman.network nap-enable` preference restores sharing after
restart; startup never enables it when the preference is false.

This replaces the previous partial `pan1`/Blueman-mechanism setup. NAP no longer
requires configuring a bridge or DHCP handler through `blueman-services`.
Existing upstream connections and manually configured bridges are not edited.
Changing DNS is handled by NetworkManager, without applet-side DNS polling.

Reference: [NetworkManager activation/lifetime API](https://networkmanager.dev/docs/api/1.46.0/gdbus-org.freedesktop.NetworkManager.html),
[IPv4 sharing](https://networkmanager.dev/docs/api/1.46.0/settings-ipv4.html),
and [BlueZ network server API](https://bluez.readthedocs.io/en/latest/network-api/).

Simulated D-Bus tests exercise registration order, multiple adapters, power and
service changes, stale activation/registration replies, cancellation, failures,
manual retry, daemon restarts and shutdown. A live iPhone check verified DHCP
assignment and Internet access through the host; the user confirmed sharing works.
Run the isolated regression test with:

```sh
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --nap
```

## AirDrop mode

AirDrop starts on demand while a paired iPhone is connected. Start it from
**AirDrop mode** in the main menu, **Send files via AirDrop…** in the iPhone's
submenu, or by initiating AirDrop on the connected iPhone. For an automatic
start, BlueZ must identify the device sending the AirDrop BLE advertisement
as that connected iPhone. The receiver advertises the Bluetooth adapter alias
when available and accepts incoming files into Downloads.

The applet starts the radio service in concurrent mode when available, which
keeps Wi-Fi connected. If concurrent mode is unavailable, it asks before
using exclusive mode, which disconnects Wi-Fi. The main-menu checkbox can
also stop a session.

The applet keeps the worker and radio ready for three minutes after the last
transfer completes, is canceled, or fails. A new transfer resets the idle timer.
On expiry it stops the worker, restores Wi-Fi when necessary, and stops the radio
service. Startup failures also schedule service shutdown after three minutes.

Incoming transfers are accepted automatically into XDG Downloads; completion
notifications list filenames and open the destination when clicked. Every session uses the three-minute idle timeout. Switching off cancels outgoing
work, stops the receiver, and releases the lease. Exclusive mode also restores
the original Wi-Fi connection before clearing the checkbox. Plugin disable and normal applet
shutdown also clean up; a running helper watches for loss of its parent.
Startup or cleanup failures are reported rather than claiming Wi-Fi recovered.
AirDrop mode is not resumed automatically after restart.

Connected paired iPhones have **Send files via AirDrop…** in their device submenu. Disconnected
phones leave the active-device section and can appear in Recent Connections.
The action is available while AirDrop is idle and starts setup after files are selected. It is disabled while an incoming or outgoing transfer is active. Incoming transfers also
block submission from an already-open file chooser. Once all incoming transfers
finish, fail or are canceled, sending becomes available again.
It opens a file chooser and targets that phone's Bluetooth **Name** as the AirDrop
receiver name. Before requesting or uploading files, the applet displays the
matched name and network endpoint for confirmation. Nearby receivers can advertise
the same name. This confirmation provides an explicit verification step;
Bluetooth pairing does not authenticate the AirDrop identity. The phone must have
AirDrop receiving enabled/open; discovery failure produces a failure notification; refusal closes progress silently. Bluetooth and AirDrop identities differ, so if their names do not
match the send fails. Other devices retain their existing OBEX sending action.

AirDrop setup reports failures. Individual incoming/outgoing transfers have replaceable desktop
notifications. Uploads show byte counts and a
progress bar, plus a percentage when the HTTP body length is known. Chunked
uploads use advertised uncompressed file sizes (`FileSize` or `TotalBytes`) when
available. If both are absent, progress shows an indeterminate bar and received
bytes; an accurate overall percentage cannot be inferred.
**Dismiss** hides progress without interrupting the operation. **Cancel** stops
that transfer, cleaning up incomplete received files while leaving AirDrop mode
active. Canceling radio setup instead ends the mode and restores Wi-Fi. After sending succeeds, the progress notification closes silently.
After receiving succeeds, it is replaced in place with the filenames and an
**Open folder** action; Cancel is removed. Clicking the notification
opens the file manager with the first received file selected, or the first source
file for an outgoing transfer. This action remains available after AirDrop mode is
switched off. If progress was dismissed, completion appears as a fresh notification.

For outgoing discovery the applet temporarily registers its anonymous BLE sender
advertisement (Apple company `0x004c`, AirDrop type `0x05`, version 3, zero contact
hashes). It owns advertising and cancels it after sending. The advertisement's
60-second safety deadline does **not** limit AirDrop mode. Owly runs sends with
`--no-ble`, so it does not toggle Bluetooth power or duplicate advertising.

Isolated GUI check (fake radio helper, no real Wi-Fi changes):

```sh
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --airdrop
/usr/bin/python3 tests/airdrop-availability.py target/debug/blueman-rs
```

## AirDrop implementation

The applet embeds the MIT-licensed Owly AWDL, Linux radio and AirDrop libraries.
Incoming and outgoing transfers run on applet-owned Tokio worker threads.
Typed channels carry progress, outcomes and cancellation to GTK. The sender
discovers the selected phone using mDNS and the radio's AWDL peer list, using
the Bluetooth alias as its local AirDrop name.

Privileged interface management runs in `airdrop-radio`, activated on the
system bus as `org.blueman.AirDropRadio`. Its polkit policy authorizes active
local users to use, start and stop it. The service journals radio changes in
`/run/blueman-rs-airdrop` and restores Wi-Fi when an exclusive lease ends.
It conflicts with the old `owlyd.service` to prevent concurrent ownership.

Build all binaries and install from a root terminal:

```sh
cargo build --release --locked --workspace --bins
bash tools/install-release.sh
```

The installer removes retired standalone helpers and aliases. AirDrop controls
are in the applet.

After installation an active local user can control the radio service:

```sh
airdrop-radio start
airdrop-radio status
airdrop-radio stop
```

The radio service reads `/etc/owly/radio.toml` and `/etc/owly/drivers.toml`
for each lease, preserving existing channel and adapter settings. The tested
AX211 uses AWDL channel 6 alongside its Wi-Fi connection. Experimental radio
tuning and firmware limitations still apply to the embedded backend.

Run the hardware-independent checks with:

```sh
cargo test --locked --workspace
dbus-run-session -- /usr/bin/python3 tests/airdrop-service.py target/debug/airdrop-radio
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --airdrop
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --airdrop-auto-unavailable
```

The service check uses the actual radio service with a fake backend on a private
bus. Applet checks exercise startup cleanup, the device send action and exclusive
mode confirmation. Live discovery and transfers require a nearby Apple device.
