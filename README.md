# blueman-rs

A Rust replacement for the Blueman Bluetooth applet and tray. One process
manages BlueZ devices and plugins, renders the tray, and handles menu actions.
It exposes both the original `org.blueman.Applet` D-Bus API and the separate
`Menu`, `StatusIcon`, and `PowerManager` interfaces used by Blueman clients.

The tray uses StatusNotifierItem and D-Bus menus when the panel supports them,
with a GTK3 status icon and popup menu as a fallback. Panel restarts recreate
the tray while retaining device sessions.

## Build and run

Build with Rust, Cargo, GTK3 development headers, and `pkg-config`. The applet
uses the installed BlueZ service and Blueman settings and companion programs.
Install the build dependencies on Debian or Ubuntu with the following commands.

```sh
sudo apt install build-essential pkg-config libgtk-3-dev
cargo build --release --locked
./target/release/blueman-rs --inspect
```

`--inspect` reads the BlueZ object snapshot and Blueman settings and prints the
resulting applet state. To launch the applet, stop any running Blueman applet
and run `./target/release/blueman-rs`. It claims `org.blueman.Applet`, registers
the enabled pairing and OBEX agents, and creates the tray when the `StatusIcon`
plugin is enabled. Use `--loglevel debug` or `--syslog` to configure logging.

To launch it at login, configure your desktop session to run the release
executable in place of `blueman-applet`.

## Checks

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs
```

The integration test requires the Blueman GSettings schemas, Python PyGObject,
D-Bus, and Xvfb (`blueman`, `python3-gi`, `dbus-daemon`, `xvfb`, and `xauth`
on Debian or Ubuntu). It runs the applet on a private session bus against fake
services with in-memory settings and a virtual display.

## Implementation

The implementation uses one GLib main loop and GIO D-Bus calls. The SNI backend
exports its D-Bus objects through zbus and dispatches actions to the GLib main
context.

| File | Responsibilities |
| --- | --- |
| `src/daemon/mod.rs` | BlueZ object cache, adapter/device/battery signals, startup and shutdown |
| `src/daemon/dbus.rs` | Old and split applet APIs, status/menu generation, standard menu actions |
| `src/daemon/plugins.rs` | Plugin switches, power/rfkill, autoconnect, notifications, game-controller screensaver inhibition |
| `src/daemon/agent.rs` | PIN/passkey/confirmation/service authorization dialogs, cancellation, default-agent registration |
| `src/daemon/network.rs` | Whole-device/profile connections, recent history, NetworkManager PAN/DUN, NAP bridge configuration and DNS-change monitoring |
| `src/daemon/serial.rs` | SDP lookup through `sdptool`, Linux RFCOMM TTY creation, mechanism/watchers, configured serial scripts |
| `src/daemon/transfer.rs` | OBEX authorization, trusted-device policy, transfer completion, collision-safe file delivery |
| `src/daemon/model.rs` | Menu wire format, version-tolerant settings, device-address and UUID parsing |
| `src/tray.rs` | Backend selection, state updates, and menu action dispatch |
| `src/sni.rs` | StatusNotifierItem, D-Bus menus, and panel update signals |
| `src/legacy.rs` | GTK3 status icon and popup menu, including markup and tooltips |

## Built-in plugins

```
Menu StatusIcon PowerManager KillSwitch ShowConnected AuthAgent StandardItems
DBusService SerialManager DisconnectItems AutoConnect DiscvManager NMPANSupport
StatusNotifierItem RecentConns Networking ExitItem GameControllerWakelock
NMDUNSupport TransferService ConnectionNotifier
```

Existing GSettings are reused, including autoconnect entries stored as old BlueZ
device paths. Missing newer schema keys use compatible defaults. Plugin switches
are available through the menu and the existing D-Bus configuration method;
the applet uses the implementations listed above.

The device manager, adapter/service preferences, and file-sender windows remain
the installed Blueman programs. Privileged rfkill, NAP and serial operations use
the installed `blueman-mechanism`. Serial discovery requires `sdptool` from BlueZ.

At idle, the applet waits for BlueZ, OBEX, settings, rfkill and desktop events.
An autoconnect timer runs only when configured services exist and Bluetooth is
powered. Pairing and file-acceptance dialogs require explicit consent; OBEX
auto-accept follows the existing trusted-device setting and temporary allowance.
Incoming names cannot escape the staging directory, and delivery never overwrites
an existing file. Cross-filesystem delivery runs outside the UI thread.

The private-bus integration test covers state and battery tooltips, both API
layouts, menu validation and actions, plugin switching, power, whole-device
connections, NetworkManager PAN, BlueZ restart, pairing caller checks and cancel,
OBEX caller checks, filename validation, and file delivery with a name collision.
Pairing dialogs, hardware rfkill, NAP/DUN, serial devices, and desktop panel
interaction need live validation. The applet's dialogs and menus use English.

## License

GPL-3.0-or-later, matching Blueman. The tray behavior and protocol implementation
are derived from the Blueman project: https://github.com/blueman-project/blueman.
