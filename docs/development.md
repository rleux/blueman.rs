# Development guide

[Feature overview](../README.md) · [Development](development.md) · [Device extensions](device-extensions.md) · [Networking and AirDrop](networking.md)

Run commands from the repository root.

## Build, install, and run

Requires Rust/Cargo, GTK3 development packages, and pkg-config. Install build
dependencies from a root terminal on Debian/Ubuntu:

```sh
apt install build-essential pkg-config libgtk-3-dev
```

Build and run as the desktop user:

```sh
cargo build --release --locked --workspace --bins
./target/release/blueman-rs --inspect
./target/release/blueman-rs
```

`--inspect` reads state without creating the applet or tray. `--loglevel debug`
and `--syslog` retain the original logging options. The normal application owns
`org.blueman.Applet` and refuses to start while another applet owns that name.

`tools/install-release.sh` installs the unified executable as
`/usr/local/bin/blueman-applet`, plus the profile compiler, KDL catalogue, and
`airdrop-radio` service.
Run the installer as root; it does not invoke sudo. It removes the former
`/usr/local/bin/blueman-tray`, which is no longer needed. Stop the previously
installed applet and tray before launching the unified applet.

Install from a root terminal:

```sh
bash tools/install-release.sh
```

Launch the installed applet as the desktop user:

```sh
/usr/local/bin/blueman-applet
```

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
| `src/daemon/airdrop/mod.rs` / `session.rs` | AirDrop sessions, confirmation, worker lifecycle, targeted sends and BLE wake-up |
| `src/daemon/airdrop/worker.rs`, `sender.rs`, `discovery.rs`, `radio.rs`, `progress.rs`, `monitor.rs` | Receive/send workers, discovery, radio leases, progress and Bluetooth triggers |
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
records trigger a rebuild. See [the profile reference](../profiles/README.md) for the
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
[the database scaling report](profile-scaling.md). With 500 W830NB-shaped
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
Edifier Logitech AirPods AirDrop AMS ANCS
```

Existing GSettings are reused, including autoconnect entries stored as old BlueZ
device paths. Missing newer schema keys use compatible defaults. Plugin switches
are available through the menu and the existing D-Bus configuration method;
the implementation does not load Python plugin modules. Plugins outside this
recorded set, such as DhcpClient, NetUsage, PPPSupport, and PulseAudioProfile, are
not included. See [porting status](porting-status.md) for the missing behavior,
available alternatives, and retained companion programs.

The device manager, adapter/service preferences, and file-sender windows remain
the installed Blueman programs. Privileged rfkill and serial operations use
the installed `blueman-mechanism`; Internet sharing uses NetworkManager.
Serial discovery requires `sdptool` from BlueZ.
These companion programs have not been rewritten.

At idle, the applet waits for BlueZ, OBEX, settings, rfkill and desktop events.
Automatic connections require configured services and powered Bluetooth.
Configured paired, trusted iPhones use a connectable BLE advertisement soliciting
ANCS (`7905f431-b5ce-4e99-a40f-4b1e122d00d0`). The phone initiates the connection;
the applet does not scan or continuously poll the phone. This works when iOS is
not advertising an address that resolves to its stored identity. Existing BlueZ
policy and extension activation handle the incoming connection. A live test on
BlueZ 5.72/Intel AX211 established BLE, service discovery and the audio transport.
The advertisement includes ANCS solicitation, discoverable flags and TX power
when supported by BlueZ. The scan response carries the adapter alias.
It requests ANCS from the phone; it does not advertise a host ANCS server.
Advertising starts at an explicit 20 ms interval for at least 30 seconds, then
switches to exactly 760 ms, following Apple's recommended discovery intervals
instead of the controller's 1,280 ms default. Resume, applet/BlueZ restart, or
disabling and re-enabling auto-connect starts a new fast phase. The one-shot
phase timer changes advertising parameters; it does not poll for the phone.
On BlueZ 5.72, advertising interval properties require `Experimental = true` in `/etc/bluetooth/main.conf`;
otherwise BlueZ ignores them and uses its default. Faster advertising does not
reset an unresponsive iPhone BLE stack.
See [Apple QA1931](https://developer.apple.com/library/archive/qa/qa1931/_index.html).

Normal **Make Discoverable** also enables BLE-first pairing when a powered,
pairable adapter supports LE advertising, the pairing agent is enabled, and
ANCS or AMS is enabled. The same behavior applies when another Bluetooth tool
makes the adapter discoverable. Keep the device unlocked in Bluetooth settings,
select the host's ` BLE` entry, and approve matching codes on both devices.
During the BLE pairing attempt the advertised host name and adapter alias have
a ` BLE` suffix (for example, `Thinkpad_X1 BLE`). The original alias is restored
when the attempt ends; an explicit user rename is preserved. Restoration waits
for BlueZ to return if its owner disappears. iOS may cache a previous name.

The applet advertises ANCS solicitation before pairing or trust is established.
It considers only newly connected ANCS-capable devices on the discoverable
adapter, verifies an LE link, and calls `Device1.Pair`. Private addresses or
BlueZ's LE bearer interface identify LE directly; on older BlueZ, a local
read-only `HCIGETCONNLIST` query verifies public-address link types. Success
requires an encrypted LE link or confirmation from the per-LE bearer interface.
A Classic bond alone does not skip the missing LE pairing step. An ongoing
Classic pairing cannot switch transport; LE bonding follows once LE connects.

ANCS/AMS activation and applet connection attempts for new ANCS peers wait until
BLE pairing finishes. Other devices retain normal Classic pairing and connection
behavior. Existing bonds and plugin preferences are preserved. Successful BLE
pairing sets trust; notification-sharing approval remains on the device.
Discoverability's existing timeout governs the listening period; **Stop being
discoverable** also stops BLE pairing. There is no separate pairing dialog,
menu action, availability polling, or SDP wake fallback. After a completed or
failed BLE attempt, toggle discoverability to start another. Re-pairing requires
explicitly forgetting the existing bond on both sides using device settings;
this flow never removes bonds automatically.

Isolated BLE-first pairing regression (fake BlueZ; no real radio use):

```sh
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --ble-pairing
```

Connect the phone once and enable **Auto-connect** in its tray submenu. This
requires a trusted, paired phone. Existing selections are preserved; the checkbox
reads addresses and device paths and writes the path format used by the original
Blueman device manager. Devices advertising Bluetooth LE HID (`0x1812`) do not
show this checkbox because BlueZ already manages their reconnection.
One solicitation per powered adapter is kept while any
eligible iPhone has auto-connect enabled, including while connected, so it remains
available after a phone disconnects. Enabling this option does not automatically
pair or trust other phones. The advertisement is removed when disabled, the
adapter powers off, BlueZ disappears, or the applet exits; late registrations are
also unregistered. Registration errors are logged without a retry loop; toggle
Auto-connect to retry. On the login1 resume event, the applet unregisters and
recreates its solicitation: after suspend, BlueZ may still report an active
registration even though the controller no longer advertises it correctly.
Resume does not enable disabled auto-connect or start availability polling.
No experimental advertisement-monitor API is required.

Other devices retain the autoconnect timer and failure backoff: 1, 2, 5 and 15
times the configured interval (normally 60 seconds). Fresh discovery updates can
trigger an earlier retry. The applet does not start normal background discovery.
Manual connections bypass the retry delay. Connection operations are queued per
device, with consecutive duplicate requests sharing the same result. Device
removal, adapter power changes and BlueZ restarts invalidate pending results.
BLE plugins use the same queue and supply their own retry timing and readiness
checks.

Isolated ANCS solicitation regression (fake BlueZ; no real radio use):

```sh
dbus-run-session -- xvfb-run -a /usr/bin/python3 tests/applet-smoke.py target/debug/blueman-rs --autoconnect-phone
```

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
