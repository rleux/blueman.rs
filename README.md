# blueman-rs

A Rust Bluetooth applet with an embedded tray icon. One process owns device
state, pairing and transfer dialogs, protocol extensions, Internet sharing,
and the tray menu. The tray uses StatusNotifierItem with D-Bus menus, with a
GTK3 status icon fallback. Panel restarts recreate the tray without restarting
device sessions.

Supports the original Blueman plugins used on the development machine, plus
Edifier, Logitech, AirPods, AMS, and ANCS extensions. Existing Blueman D-Bus APIs
remain available for companion tools; the embedded tray calls the backend
directly.

## Build and run

Requires Rust/Cargo, GTK3 development packages, and pkg-config. On Debian/Ubuntu:

```sh
sudo apt install build-essential pkg-config libgtk-3-dev
cargo build --release --locked --workspace --bins
./target/release/blueman-rs --inspect
./target/release/blueman-rs
```

`--inspect` reads state without creating the applet or tray. `--loglevel debug`
and `--syslog` retain the original logging options. The normal application owns
`org.blueman.Applet` and refuses to start while another applet owns that name.

`tools/install-release.sh` installs the unified executable as
`/usr/local/bin/blueman-applet`, plus the profile compiler and KDL catalogue.
Run the installer as root; it does not invoke sudo. It removes the former
`/usr/local/bin/blueman-tray`, which is no longer needed. Stop the previously
installed applet and tray before launching the unified applet.

`src/tray.rs` connects backend state and actions to `src/sni.rs` and
`src/legacy.rs`. GTK3's deprecated StatusIcon has no high-level gtk-rs binding;
a small GLib wrapper binds its type.

## Checks

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --w830
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --send-files-menu
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --profile-reload
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --profile-reload --w830
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --lifecycle
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --autoconnect
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --autoconnect-retry
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --connections
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --edifier-startup-retry
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --edifier-startup-retry --w830
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --edifier-connect-retry-reset
```

The integration checks require PyGObject and Xvfb. They use private D-Bus buses,
fake BlueZ/OBEX/NetworkManager services, and a virtual display; they never toggle
real Bluetooth or disconnect devices. The lifecycle check covers embedded SNI
registration, menu actions and updates, GTK fallback, panel restarts, and keeping
the backend and tray in the same process.

Manual panel checks remain necessary for GTK mouse/keyboard interaction and
desktop-specific rendering. No memory or CPU improvement is claimed yet.

## Native applet

Build and inspect without changing the running applet:

```sh
cargo build --release --locked --bin blueman-rs
./target/release/blueman-rs --inspect
```

`--inspect` reads BlueZ's object snapshot and Blueman's existing settings. It does
not own `org.blueman.Applet`, register pairing/OBEX agents, or change adapter state.
The normal command owns that name and refuses to start while another applet owns
it.

Connected devices advertising OBEX Object Push (UUID 0x1105) have a **Send Files…**
action in their device submenu. It opens the file chooser with that device and
its adapter already selected. Devices without Object Push support have no send
action; there is no global send-files item.

The implementation uses one GLib main loop and GIO D-Bus calls:

| File | Responsibilities |
| --- | --- |
| `crates/device-profile` | Owned profile schema and optional binary format shared by the runtime and compiler |
| `crates/profilec` | Standalone KDL-to-binary compiler; parser dependencies stay here |
| `profiles/` | KDL descriptions of the four built-in devices and configuration reference |
| `src/daemon/mod.rs` | BlueZ object cache, adapter/device/battery signals, startup and shutdown |
| `src/daemon/dbus.rs` | Old and split applet APIs, status/menu generation, standard menu actions |
| `src/daemon/plugins.rs` | Plugin switches, power/rfkill, autoconnect, notifications, game-controller screensaver inhibition |
| `src/daemon/agent.rs` | PIN/passkey/confirmation/service authorization dialogs, cancellation, default-agent registration |
| `src/daemon/connection.rs` | Device-independent connection queue, whole-device/profile dispatch, retry scheduling and recent history |
| `src/daemon/network.rs` | NetworkManager PAN/DUN clients and cancellable activation tracking |
| `src/daemon/network/sharing.rs` | NAP advertising, shared IPv4 bridge, tray controls and lifecycle cleanup |
| `src/daemon/serial.rs` | SDP lookup through `sdptool`, Linux RFCOMM TTY creation, mechanism/watchers, configured serial scripts |
| `src/daemon/transfer.rs` | OBEX authorization, trusted-device policy, transfer completion, collision-safe file delivery |
| `src/daemon/model.rs` | Menu wire format, version-tolerant settings, device-address and UUID parsing |
| `src/daemon/extensions/` | Shared profile matching, session status, action routing, GATT queries and progress notifications |
| `src/daemon/extensions/catalogue.rs` | Startup freshness, compiler invocation, index matching and fallback selection |
| `src/daemon/extensions/reload.rs` | Directory monitoring, debounced background rebuilds and atomic catalogue replacement |
| `src/daemon/extensions/profiles.rs` | Five built-in fallback descriptions for installations without a usable database |
| `src/daemon/extensions/controls.rs` | Typed cached values, command encoding, readback verification and menu generation |
| `src/daemon/edifier.rs` | Audio/control association, connection lifecycle and normalization of codec replies |
| `src/daemon/edifier_protocol.rs` | Separate W820NB V1 and W830NB V2 framing/decoding and captured-frame tests |
| `src/daemon/logitech.rs` | Read-only HID++ backend, identity validation and getter queries |

The device backends use the extension runtime. Immutable profiles are shared
between sessions; each device keeps its own busy/error state and typed value cache.
The `blueman-rs-profile` crate owns the description types and value-range checks;
GLib device matching, packet codecs, mutable sessions and menu rendering stay in
the daemon. Edifier V1/V2 select codec families independently of device identity.
Menus dispatch typed `Refresh`, `Set(control, value)` and `PowerOff` commands
through the runtime. GATT sessions own subscription state, query timeouts, reply
matching and cancellation; a cancelled query cannot consume a later query's reply.

The runtime loads profiles from a compiled database. Profiles describe control
types and bounds, write templates, readback
requirements, side effects, retry/settling times and menus. Verification uses the
correlated response, so cached or unsolicited values cannot confirm a setting.
Query plans select always-read, cached and optional fields; notifications and
manual refresh can invalidate cached queries. Timer states distinguish off,
reported minutes and an unreported duration, and mute restores the last nonzero
value. HID++ feature order is profile data; its feature discovery, getter allowlist
and feature decoders remain in the backend. The daemon retains only the matching
index and profiles needed by active sessions. Discovery/menu filtering uses index
metadata; connected devices load their full descriptions on demand. BLE reconnect
eligibility can also load a candidate description to associate its model name
with an active audio device. Loaded descriptions are shared through weak references
and released after the last session or operation drops them; update passes prune
expired weak entries. Each store pins its immutable generation path.

The test-only `tests/fixtures/extension-profile.rs` describes an additional device
and controls using the existing codec. Its public control IDs differ from the
normalized reply fields; menus, availability, bounds, mute memory and verification
follow that binding. The fixture tests run profile matching, generated menu actions,
fragmented wire replies, readback failures, query invalidation and session cleanup
through the on-disk loader.
The synthetic profile is not installed in the built-in catalogue. Run them with
`cargo test --locked fixture_`.

The schema crate can be checked independently with
`cargo test --locked -p blueman-rs-profile`. Its integration test consumes the same
device fixture as the daemon tests. `cargo tree --locked -p blueman-rs-profile`
shows that its default build has no dependencies; no GTK, D-Bus or text parser is
needed to use the profile types.

The crate's optional `binary` feature adds Serde, Postcard and CRC32 support.
`encode_index` / `read_index` store only profile IDs, plugin IDs and device
selectors; `encode_profile` / `read_profile` store one complete description.
Keeping these records separate lets the loader retain the matching index and
load individual profiles as devices connect. The daemon enables the `database`
feature; no KDL parser is linked into it.

Each record has a 16-byte header: `BTDB`, a little-endian u16 format version
(currently 2), a kind byte (1 index, 2 profile, 3 generation manifest), a zero reserved byte, a
little-endian u32 payload length and a little-endian CRC32. The CRC covers the
first 12 header bytes followed by the Postcard payload. Schema field or enum
ordering changes require a new format version. Checksums detect corruption;
they do not authenticate a database.

Readers reject unknown versions, wrong record kinds, truncation, trailing data
and bad checksums. They cap payload allocation at 1 MiB per index and 256 KiB per
profile, and check sequence lengths before reserving storage (4096 index entries,
256 items in other sequences). Validation also checks unique IDs/selectors,
transport compatibility, control bounds, menu references, packet parameters and
operation limits: at most 64 controls, 16 write branches or readback retries,
255 bytes per packet and 30 seconds per delay. Profiles are finite, nonrecursive
records; strings are bounded by the payload size. Encoders enforce the same
limits as decoders. Tests include all built-in profiles, the device fixture
executed after binary decoding, and an index containing 500 devices:

```sh
cargo test --locked --workspace
cargo test --locked -p blueman-rs-profile --features binary
```

Compile the text catalogue independently of the daemon:

```sh
cargo build --locked -p blueman-rs-profilec
./target/debug/blueman-rs-profilec profiles target/profile-db
```

The output is a reusable cache directory. Unchanged inputs report `Unchanged`
without parsing KDL. Edits, additions, deletions or renames rebuild the complete
catalogue; SHA-256 content fingerprints also detect edits that preserve mtimes.
The fingerprint includes source filenames, and freshness also checks the binary
format, compiler revision and hashes of every output record. Missing or damaged
records trigger a rebuild. See [the profile reference](profiles/README.md) for the
language and examples.

Each build creates an immutable `generations/gen-...` directory containing
`index.bin`, `profiles/<id>.bin` and `manifest.bin`. After writing and syncing the
complete generation, the compiler atomically replaces a relative `current`
symlink. Readers resolve it once and use that generation path for all subsequent
reads. An OS writer lock serializes concurrent helpers, which recheck freshness
after acquiring it. Invalid input and partial-write failures preserve the last
good generation; sources changing during compilation cause the update to fail
for retry. Ordinary failures clean up staging files. Each open `Store` holds a
shared OS lock on its generation directory. Cleanup takes the writer lock and
removes only recognized, non-current generation directories whose exclusive
locks can be acquired immediately. A reader in another process can therefore
continue loading profiles from a retired generation. Process exit releases its
lease automatically; a later cleanup check can reclaim that generation.

Helper updates (including unchanged or failed builds) also collect abandoned
`.staging-<pid>-<time>-<counter>` directories and temporary `.current-...`
symlinks. Unknown names and generation symlinks are left alone. An invalid current
pointer or symlinked generations directory stops collection; without a current
pointer, complete generations are retained for recovery. Direct path access
does not hold a reader lease; use `Store` when keeping an index for later loads.

The shared crate's optional `database` feature provides streaming fingerprint
checks and generation resolution without a KDL dependency. The compiler is a
separate workspace package and executable; KDL is used by the daemon only in
tests. The runtime fixture tests compile text and execute profiles read from disk;
all four KDL descriptions are compared with the built-in catalogue. Loader tests
cover a 500-device database, shared profile ownership, release and generation
pinning. The Edifier D-Bus integration tests use a private compiled database.

At normal daemon startup, a fresh cache is used directly. A missing, stale or
damaged cache invokes `blueman-rs-profilec`, which rechecks freshness under its
writer lock. The daemon streams fingerprints without parsing or retaining source
text. If compilation fails, it tries the existing generation, then the four
built-in fallback profiles. A profile that fails binary/identity validation is
unavailable and logged. `--inspect` reads an existing index or uses the built-in
fallback; it never invokes the compiler or writes the profile cache.

Build the helper with `cargo build --workspace --locked` and install it alongside
the applet (or on `PATH`). Install `profiles/*.kdl` under
`<prefix>/share/blueman-rs/profiles` or the user's data directory. Configuration:

| Environment variable | Default |
| --- | --- |
| `BLUEMAN_RS_PROFILE_SOURCE` | First existing directory: `$XDG_DATA_HOME/blueman-rs/profiles` (normally `~/.local/share`), executable prefix's `share/blueman-rs/profiles`, `/usr/share/blueman-rs/profiles`; debug builds also try this source tree's `profiles/` |
| `BLUEMAN_RS_PROFILE_CACHE` | `$XDG_CACHE_HOME/blueman-rs/profiles` (normally `~/.cache/blueman-rs/profiles`) |
| `BLUEMAN_RS_PROFILE_COMPILER` | `blueman-rs-profilec` alongside the applet, then on `PATH` |

An explicit source directory replaces the default catalogue; it should contain
all desired devices. With no source directory, an existing cache or the built-in
fallback is used. No binary rebuild is needed.

The daemon monitors the selected source directory and the cache's `current`
pointer. Changes are debounced for 250 ms; a single background worker checks
freshness and invokes the compiler when necessary. Changes arriving during a
build trigger another check afterward. GTK/D-Bus remains responsive while the
worker runs. Directory replacement is detected through parent monitors, and
missing directories are watched through their nearest existing ancestors.
`SIGHUP` also requests a check. Failed reloads keep the current in-memory
catalogue; they do not switch a running daemon to fallback data.

New device sessions use the latest successfully loaded generation. Existing
sessions and in-flight commands retain their immutable profiles, including when
an entry changes ID or is removed. A Logitech session ends on device disconnect;
an Edifier session ends when its audio device disconnects (temporary BLE control
connections belong to that session). Reconnecting or disabling/re-enabling the
extension applies new controls and menus. Old indexes are released at reload;
old profile data is released when its sessions finish. Shutdown cancels watches
and debounce timers without waiting for a compiler worker; a helper already
running may finish publishing a complete cache generation. Reload workers also
attempt cleanup without waiting for another writer. After swapping catalogues,
one additional worker pass can reclaim the old store's released generation.
Sessions already own their full profiles, so deleting those retired files does
not interrupt active commands. There is no periodic cleanup timer; reader-held
generations released later are reclaimed on the next update or reload check
(including `SIGHUP`). Cleanup errors are reported without rejecting a valid build
or reload.

Reproducible release-build measurements are in
[the database scaling report](docs/profile-scaling.md). With 500 W830NB-shaped
device descriptions, the loader retains about 107 KiB of live heap for the index
and two loaded profiles, versus 10 MiB when all profiles are loaded. At 1000
devices those values are 173 KiB and 20 MiB. Repeated loads share descriptions;
release returns live heap to the index plus 192 bytes of cache bookkeeping.
These figures cover the loader, not total GTK daemon memory. RSS can remain high
after releasing objects because the allocator retains pages.

On the measured machine, a 500-device initial compilation takes about 5.5 s,
including durable per-file publication; the daemon's unchanged freshness check
takes about 12 ms. The first startup without a usable cache still waits for that
compilation. The report includes method, timing limits and commands for running
the allocator/RSS probe and compiler benchmark without changing daemon behavior.

The supported built-in plugin set is:

```
Menu StatusIcon PowerManager KillSwitch ShowConnected AuthAgent StandardItems
DBusService SerialManager DisconnectItems AutoConnect DiscvManager NMPANSupport
StatusNotifierItem RecentConns Networking ExitItem GameControllerWakelock
NMDUNSupport TransferService ConnectionNotifier
Edifier
```

Existing GSettings are reused, including autoconnect entries stored as old BlueZ
device paths. Missing newer schema keys use compatible defaults. Plugin switches
are available through the menu and the existing D-Bus configuration method;
the implementation does not load Python plugin modules. Plugins outside this
recorded set, such as NetUsage, PPPSupport, and PulseAudioProfile, are not included.

The device manager, adapter/service preferences, and file-sender windows remain
the installed Blueman programs. Privileged rfkill and serial operations use
the installed `blueman-mechanism`. Serial discovery requires `sdptool` from BlueZ.
These companion programs have not been rewritten.

At idle, the applet waits for BlueZ, OBEX, settings, rfkill and desktop events.
An autoconnect timer runs only when configured services exist and Bluetooth is
powered. Failed connections wait progressively longer: 1, 2, 5 and 15 times the
configured interval (normally 60 seconds). Fresh discovery updates can trigger
an earlier retry, with at least 30 seconds between sighting-triggered attempts;
the applet does not start background discovery. Manual connections bypass the
retry delay. Connection operations are queued per device, with consecutive
duplicate requests sharing the same result. Device removal, adapter power changes
and BlueZ restarts invalidate pending results. BLE plugins use the same queue
and supply their own retry timing and readiness checks.

Pairing and file-acceptance dialogs require explicit consent; OBEX
auto-accept follows the existing trusted-device setting and temporary allowance.
Incoming names cannot escape the staging directory, and delivery never overwrites
an existing file. Cross-filesystem delivery runs outside the UI thread.

The private-bus integration test covers state and battery tooltips, both API
layouts, menu validation and actions, plugin switching, power, whole-device
connections, NetworkManager PAN, BlueZ restart, pairing caller checks and cancel,
OBEX caller checks, filename validation, and file delivery with a name collision.
Tests use fake services, in-memory settings and a virtual display. The live
`--inspect` check is read-only. Actual pairing input/acceptance, hardware rfkill,
NAP/DUN, serial devices, and desktop interaction still need hardware validation.
The native applet's dialogs/menu wording currently use English.

### Edifier headphone controls

When a supported headphone's audio side is connected, the tray briefly connects its BLE
control side and adds controls to the audio device submenu, including noise-cancellation / ambient / normal
radio items, a gaming-mode checkbox, and **Refresh status**. The audio entry's
tooltip also shows the current mode. Both SNI and GTK trays render toggle states.

The submenu also shows ambient strength (−3…+3) and prompt volume (0…15), with
weaker/stronger and quieter/louder actions. Changing ambient strength enables
Ambient sound mode; the menu tooltip states this before the action is selected.
**Mute prompts** sets the device's prompt-volume register to zero. Unmuting restores
the last non-zero level seen in the current connection, or level 1 if the applet
started with prompts already muted. Playback volume is unaffected, and startup
does not change either setting.

Power and information items include:

- Hardware sleep timer: off, 15, 30, 60, or 120 minutes. Setting a duration restarts
  it. The displayed duration is the last headphone report, not an applet countdown;
  read-back allows one minute of elapsed time. A duration the firmware does not
  report is shown as unknown rather than invented.
- Idle power-off after 30 minutes without audio, when the firmware reports that
  capability's current state. The tested W820NB firmware `01.00.01` did not answer
  the documented `D7` getter on two attempts, so its toggle is disabled. Explicit
  **Refresh status** retries it; unsupported idle queries are not repeated at idle.
- **Power off headphones**, which connects BLE and sends the hardware power-off command
  when selected. Use the headphones' physical power button to turn them on again.
- Firmware version in the submenu. Each connected device has its own line in the
  tray's hover tooltip, with battery shown as `🔋58%`. The audio line uses the lower
  available value from the last BLE reading and BlueZ's audio reading; there are no
  battery rows in the dropdown.

Startup only reads these settings. Sleep and idle changes are verified by reading
the device back. Power-off expects the BLE connection to disappear and handles
the resulting ATT error without sending another getter to the powered-down device.
Fake-device tests cover timer setting/cancel/mismatch, idle support and missing
idle replies, distinct battery values, and a delayed disconnect during power-off.
The live firmware and battery queries are read-only; real sleep/idle settings and
remote power-off are not exercised during development.

The implementation accepts the W820NB service UUID
`48093801-1a48-11e9-ab14-d663bd873d93` and W830NB service UUID
`4809e001-1a48-11e9-ab14-d663bd873d93`, with their documented RX/TX characteristics.
It queries the headset's audio MAC to associate the BLE control link with the
audio entry. Each model has its own frame and mode codec. Other Edifier protocols are not guessed. It does not
connect additional devices automatically.

W830NB uses `AA EC` requests, a big-endian 16-bit data length, an 8-bit encoded-byte
sum, and XOR `A5` on data bytes. Mode replies carry profile index 16; cancellation
is mode 1, ambient is 4, and normal is 5. These three modes were correlated with
the owner's selected modes. The noise setter includes profile 16, and selecting
ambient also requires its strength byte. A previously reported strength is reused;
the first selection uses neutral strength when none has been reported. W820NB
mode values and framing remain unchanged.
Actual W830NB replies are retained in `tests/fixtures/w830nb-frames.txt` without
unit-specific addresses. A live probe verified writing the current noise/music
settings, prompt mute/read-back/restore, and starting/cancelling a two-hour timer;
the original prompt level and timer-off state were restored. Live mode-transition
tests established the required noise prefix and confirmed the full ambient state;
the original Ambient setting was restored. W830NB gaming-on sends `09 01 06`, and
music/off sends `09 00`; read-back allows a bounded settling period for DSP changes, with a three-second per-headset cooldown after listening-mode transitions before another setting command.

The W830NB custom-EQ reply is read to display its four band centers. Gain/Q editing,
extra spatial modes and multipoint controls are not exposed because those
model-specific mappings have not been independently verified. Both models label
the toggle **Game mode**; the W830NB's exact Gaming/Spatial profile name remains
unconfirmed. It uses commands `09`/`08`, and other scene values are not presented
as named presets.

When audio connects, the applet briefly connects the known Edifier BLE endpoint,
reads its settings, then disconnects it. Menu actions reconnect, apply and read
back the requested setting, refresh status, and disconnect again. BLE connection
notifications are suppressed. Menu values are snapshots and may be stale after
using physical controls; use **Refresh status** to read them again. There is no
periodic BLE polling. Disabling the Edifier plugin disconnects its BLE control
link without intentionally disconnecting audio.

Selecting a headphone command shows a progress notification without action buttons;
the desktop's normal close control can dismiss it. Its bar
advances through the connection, action and disconnect, then the notification closes.

The protocol reference is
[mEDIFIER](https://github.com/wh201906/mEDIFIER/tree/10056b51ce1b354fdf2b18e35e61f8a0b8520cd5).
Its MIT notice is retained in `THIRD_PARTY_NOTICES`. Read-only status queries have
been verified on the connected W820NB. Fake-GATT tests cover fragmented replies,
radio/check state, commands and read-back mismatch, timeout recovery, notification
updates, disconnect/reconnect, level boundaries, mute restoration, and absence of
idle status polling. Prompt volume zero was accepted and read back on the W820NB;
the original level was restored afterward. Ambient-strength writes are tested
against the fake GATT service.

## Logitech mice (read-only)

The device submenus for the **Logitech M650** and **Logitech Pebble** show supported sensitivity, DPI range, firmware,
bootloader, middle/Back/Forward mappings and diversion state, and wheel reporting
mode. Values are snapshots taken on connection or **Refresh status**. Read-only
rows cannot change DPI, buttons, wheel settings, or firmware. Battery remains in
the per-device tooltip; the kernel/BlueZ report takes precedence over a HID++
snapshot. Disable the **Logitech** plugin to remove this integration.

The applet uses the existing Bluetooth HID connection and verifies the mouse's
Bluetooth address and model identity (`046D:B02A` or `046D:B021`). Queries run outside the GUI thread with
bounded timeouts; there is no periodic status polling or extra BLE connection.
HID++ requests are restricted to an explicit getter allowlist.

Raw HID access requires this one-time setup for the active local desktop user:

```sh
sudo sh tools/install-m650-access.sh
```

The udev rule matches only Bluetooth M650 and Pebble M350 devices and grants no world access.
After installing it, select **Refresh status**. If permission or a device reply is
unavailable, the submenu reports that state instead of showing guessed settings.

Protocol references: [Logitech HID++ documentation](https://github.com/Logitech/cpg-docs/blob/master/hidpp20/README.rst)
and [Solaar](https://github.com/pwr-Solaar/Solaar). Unit tests use the captured M650
DPI, firmware and button replies to check parsing, getter restrictions and reply
matching. Integration tests cover unavailable raw access, refresh, plugin state
and reconnect without accessing a real mouse.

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

## License

GPL-3.0-or-later, matching Blueman. The tray behavior and protocol implementation
are derived from the Blueman project: https://github.com/blueman-project/blueman.

## AirPods (WIP, hardware untested)

The **AirPods** plugin independently implements the AirPods Accessory Protocol
(AAP) over a Classic Bluetooth L2CAP control channel, PSM `0x1001`. Pair and
connect normally through BlueZ; the applet opens controls when the device
advertises SDP UUID `74ec2172-0bad-4d01-8f77-997b2be0722a`. This is separate from
the iPhone AMS/ANCS BLE services and does not change audio profiles or routing.

The device submenu shows reported left/right/case or headset battery levels,
with charging status in tooltips. Disconnected or unknown components have no
percentage; the case is excluded from the applet's headphone battery estimate.
Known models get noise controls after reporting their current mode. The KDL
catalogue enables Off/ANC/Transparency for Pro 1 and Max, and adds Adaptive for
Pro 2, Pro 3 and AirPods 4 ANC. Unknown models use a battery-only profile.
These are reference-based capability lists, not hardware compatibility claims.

`backend="aap"` uses an SDP `match` with an optional `models` child listing the
literal model IDs reported by AAP metadata. Model-specific descriptions take
precedence over the generic description. See `profiles/airpods*.kdl`; new model
IDs and choices can be supplied by updating the text catalogue. Transport and
packet decoding remain in Rust. The built-in fallback supports battery only.
Profile binary format 2 requires rebuilding/installing **both** the applet and
`blueman-rs-profilec`; cached format-1 records are rejected and rebuilt from KDL.

Initialization waits for the handshake ACK, allows a bounded grace period for
an optional feature ACK, and requests pushed state. A missing battery report
causes one notification-request retry after two seconds. I/O is nonblocking and
cancellable, and operation deadlines bound failed setup and writes. A changed
BlueZ owner, disconnect, blocked device, powered-off adapter or disabled plugin
retires the session. A protocol failure exposes **Reconnect AirPods controls**
without an automatic retry loop or changing the audio connection.

Noise writes use the common profile encoder and require a fresh matching mode
notification; an old cached mode cannot confirm a command. Some references warn
that Adaptive changes may not echo a mode report; these will time out instead
of claiming success. Ear-detection automation, rename, head tracking, encrypted
BLE advertisement decoding and cross-device synchronization are not implemented.

Protocol references only; no LibrePods source is copied or linked:
[upstream AAP definitions](https://github.com/librepods-org/librepods/blob/main/docs/AAP%20Definitions.md),
[upstream Linux implementation](https://github.com/librepods-org/librepods/tree/main/linux),
and the local `librepods-rs` reference repository.
The documented/Android notification request has four trailing `ff` bytes;
upstream Linux uses five. This implementation uses the documented four-byte
mask. Real hardware must verify that choice, timing and model behavior.

Tests use Unix sequence-packet sockets, synthesized wire fixtures and compiled
profiles. They cover handshake ordering, absent optional ACKs, state decoding,
model selection, command confirmation/timeouts, malformed packets and read
cancellation. No real Bluetooth connection or hardware validation was performed.

## Apple Media Service (WIP)

Connection recovery is experimental. BLE activation requires a reachable phone;
unlocking it may be necessary. Stable iPhone audio relay is not yet verified.
Playback commands have simulated coverage; the live check verified subscriptions.

The **AMS** plugin exposes each connected iPhone as an MPRIS player on the
session bus, with its phone name and active media app as the identity. Xfce's
PulseAudio panel menu (enable **Media Player Control**), other MPRIS clients, and
media-key tools can control play/pause and previous/next tracks. Capabilities
follow the commands reported by the phone; PlayPause falls back to separate
Play/Pause commands when the phone does not provide a toggle command.

Title, artist, album, duration, playback status, and reported volume update from
AMS notifications without polling. Position is estimated from the phone's
playback timestamps; significant corrections emit Seeked. Absolute seeking,
Stop and opening URIs are unsupported. Repeat and shuffle use the phone's queue
state and supported advance-mode commands. Absolute volume changes are adapted
using volume up/down steps and reported levels; the result is limited to the
phone's hardware steps. Missing feedback stops an adjustment with an error.
The existing audio stream volume slider continues to control host output volume.
Truncated metadata is marked with an ellipsis; full attribute reads are not implemented.

Player names are `org.mpris.MediaPlayer2.blueman_rs_<adapter>_dev_<address>` and the
object path is `/org/mpris/MediaPlayer2`. Phones use separate D-Bus connections
and exports disappear when AMS is disabled, its session is replaced, or the phone
disconnects. The device submenu shows read-only player/title rows and supported
Like, Dislike, Bookmark, Skip forward and Skip backward buttons. AMS does not
define skip intervals, so those buttons cannot provide timed MPRIS seeking.
Activation and **Retry Apple Media Service** remain available when needed. No KDL
profile is required for this protocol backend.

AMS and ANCS share BLE activation. They can start from cached GATT services while
Classic discovery is unresolved. Offline StartNotify success is insufficient:
setup completes only when the required characteristics report Notifying=true.
Activation briefly discovers LE devices and connects through the shared device
coordinator. A second connection attempt opens LE after Classic profiles resolve.
Concurrent plugins share each attempt. Recovery stops after three attempts;
authorization errors leave Retry without repeated connection attempts. Discovery
is released on success, failure, or cancellation, and audio links are not disconnected.
A stopped subscription triggers a fresh session and activation.

If characteristics are not cached yet, the device submenu offers **Activate Apple
Media Service** or **Activate iPhone notifications** to discover the GATT service.

Protocol: [Apple Media Service specification](https://developer.apple.com/library/archive/documentation/CoreBluetooth/Reference/AppleMediaService_Reference/Specification/Specification.html), [MPRIS interface](https://specifications.freedesktop.org/mpris/latest/Player_Interface.html).

Isolated test (no real Bluetooth device needed):

```sh
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ams
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --mpris-multi
```

## Apple Notification Center Service

The **ANCS** plugin mirrors iPhone notifications through the desktop notification
service. It shows the title, subtitle, and message; the sending app identifier
appears with the phone name. Modified events replace the same desktop notification,
and removed events close it. Locally dismissed notifications stay dismissed for
that ANCS session. Silent, pre-existing, and modified events suppress sound.
Notification text is escaped for desktop markup and is not written to logs or disk.

ANCS attaches to a paired or trusted device and uses the shared BLE activation
path described above. iOS must authorize notification sharing. Setup or delivery failures expose **Retry iPhone
notifications** in the device submenu. Disabling ANCS or disconnecting releases
subscriptions, closes mirrored notifications, and clears session state.

Attribute requests run one at a time with a five-second timeout. The runtime
tracks up to 64 active notifications per phone, coalesces pending updates by ID,
and bounds each response to 4 KiB. Titles/subtitles are requested up to 256 bytes
and messages up to 2048 bytes. If the phone exposes only Notification Source,
notifications show a generic message because details cannot be retrieved.
Malformed responses or timeouts require Retry to reset the response stream.

Phone notification actions and friendly app-name lookup are not implemented.
There is no KDL profile requirement for this protocol backend.

Protocol: [Apple ANCS specification](https://developer.apple.com/library/archive/documentation/CoreBluetooth/Reference/AppleNotificationCenterServiceSpecification/Specification/Specification.html).

```sh
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ancs
```

Additional BLE regression scenarios:

```sh
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ams --ancs
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ams --ancs --ble-cancel
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ams --ble-busy
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ams --ble-unavailable
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ancs --ble-no-cache
```
