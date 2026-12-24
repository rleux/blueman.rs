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

## Bluetooth clipboard sharing

On two Linux hosts running blueman.rs, bond and trust each host on the other,
then connect over authenticated Bluetooth Classic. The applet advertises its
clipboard service over Bluetooth SDP. **Share clipboard** and **Auto share
clipboard** are available under connected, trusted devices that advertise the
service. Select **Share clipboard** to send text or a PNG image up to 8 MiB.
The applet asks for sender confirmation above one estimated second, using
64 KiB/s as the estimated transfer rate. Clipboard sharing uses Bluetooth
directly and works with Wi-Fi off.

The receiver asks before replacing its clipboard. Received content is available
in **CLIPBOARD** for regular paste and in **PRIMARY** for middle-click paste
where the desktop supports it. **Allow for This Session**
accepts new offers from that trusted device until the applet closes. If the
desktop supports clipboard change notifications, **Auto share clipboard**
sends new copies to the selected device while connected. It starts unchecked
on each applet launch and still asks the sender to confirm large transfers.
Content received from another applet is excluded from automatic sharing.

## Bluetooth mouse sharing

On two Linux hosts running the X11 version of the desktop session, connect and
trust both hosts over Bluetooth Classic. The applet publishes a separate SDP
service for mouse sharing. Only connected, trusted peers that advertise it
show **Disable share**, **Share mouse (left)**, and **Share mouse (right)**.

Select the side where the other screen sits. On the other host, choose the
opposite side for the first host. Push briefly past the selected edge to move
the pointer onto the other screen. Motion, buttons, and scrolling go to that
screen until you cross back, press **Left Win+Escape**, or the connection closes.
Crossing preserves the vertical position as a fraction of the display height.
Use **Disable share** to turn mouse sharing off. It is selected by default,
and any change lasts for the current applet session.

The applet combines pending mouse movement and wheel ticks, and drops movement
that has waited too long to be useful. It waits for the receiver to apply each
event before sending the next. Both hosts need an applet with the same mouse
protocol version.

## AirDrop mode

Pair and connect the two devices in Bluetooth settings. In the paired device's submenu,
choose **Send files via AirDrop…** and select your files. The applet wakes
nearby AirDrop receivers and searches for the selected device automatically.
Both Linux machines need AirDrop-compatible Wi-Fi hardware and the radio
service.

On the receiving machine, the BlueZ advertisement monitor can start AirDrop
automatically when it sees the wake-up advertisement from a nearby, unblocked
device. Automatic startup uses concurrent mode and keeps Wi-Fi connected.
Turn on **AirDrop mode** manually if the monitor is unavailable or misses the
advertisement, or if you need to approve exclusive mode. The receiver
advertises its Bluetooth adapter alias when available.

The applet keeps the worker and radio ready for three minutes after the last
transfer completes, is canceled, or fails. A new transfer resets the idle timer.
On expiry it stops the worker, restores Wi-Fi when necessary, and stops the radio
service. Startup failures also schedule service shutdown after three minutes.

Confirm each incoming offer before files are saved in XDG Downloads. Completion
notifications list filenames and open the destination when clicked. Every session uses the three-minute idle timeout. Switching off cancels outgoing
work, stops the receiver, and releases the lease. Exclusive mode also restores
the original Wi-Fi connection before clearing the checkbox. Plugin disable and normal applet
shutdown also clean up; a running helper watches for loss of its parent.
Startup or cleanup failures are reported rather than claiming Wi-Fi recovered.
AirDrop mode is not resumed automatically after restart.

The send action is available before discovery for connected, paired devices
with an AirDrop advertisement or compatible Bluetooth LE interfaces. The applet hides it for
devices identified as peripherals, such as keyboards and headphones, unless
they explicitly advertise AirDrop. The applet verifies AirDrop support over
AWDL and matches the advertised receiver name against the paired device's
Bluetooth name or alias. It also checks the name without the temporary
` BLE` suffix used during pairing. If several receivers match, the send stops.
A unique name match requires confirmation before uploading. Keep the Bluetooth
alias and the receiver's AirDrop name consistent. **Send Files…** remains
available for Bluetooth OBEX peers. Active transfers temporarily disable
AirDrop sending.

Two Linux applets can skip sender confirmation when BlueZ exposes an active
Classic Bluetooth bond, both applets trust the peer, and the connection uses
authenticated encryption. When BlueZ does not expose `SecurityLevel`, the sender
checks the existing Classic connection through the kernel. The Bluetooth
companion listener runs while AirDrop is enabled, including when its Wi-Fi
session is idle. A trusted request starts
the receiver in concurrent mode and returns its AWDL address and TLS certificate
fingerprint. The sender verifies that fingerprint on the transfer connection
before it offers any files. A mismatch stops the send. iPhones and peers without
the companion service use the normal discovery and confirmation path. Incoming
offers still require acceptance.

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
uses mDNS and asks known AWDL peers directly for AirDrop discovery. The Bluetooth
alias is its local AirDrop name.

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
