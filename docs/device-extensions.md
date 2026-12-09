# Device extensions

[Feature overview](../README.md) · [Development](development.md) · [Device extensions](device-extensions.md) · [Networking and AirDrop](networking.md)

Run commands from the repository root.

## Edifier headphone controls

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

## iPhone Bluetooth extensions

BlueZ reported these seven Apple-specific service UUIDs on a paired iPhone.
The services exposed can vary with the phone and connection state.

| Service | Transport | UUID | Blueman.rs support |
| --- | --- | --- | --- |
| Apple Notification Center Service (ANCS) | BLE | `7905f431-b5ce-4e99-a40f-4b1e122d00d0` | [Notification mirroring and actions](#apple-notification-center-service) |
| Apple Media Service (AMS) | BLE | `89d3502b-0f36-433a-8ef4-c502ad55f8dc` | [Playback controls and metadata via MPRIS](#apple-media-service-wip) |
| Apple Nearby | BLE | `9fa480e0-4967-4542-9390-d343dc5d04ae` | Not implemented |
| Apple Continuity | BLE | `d0611e78-bbb4-4591-a5f8-487910ae4366` | Not implemented |
| AAP Client | Classic | `1ff31936-572e-4b36-a2bf-b2409b1aa6f4` | Not implemented. The [AirPods plugin](#airpods-wip-hardware-untested) talks to the complementary service on AirPods. |
| Wireless iAP v2 | Classic | `02030302-1d19-415f-86f2-22a2106a0a77` | Not implemented |
| Wireless iAP | Classic | `00000000-deca-fade-deca-deafdecacafe` | Not implemented |

The phone also exposes standard Bluetooth profiles for audio, media control,
hands-free calls, networking, phonebook access, and message access.
[AirDrop](networking.md#airdrop-implementation) uses BLE advertisements to
trigger discovery and AWDL for transfers, so it has no entry in this service list.

The undocumented service names come from
[iPhone Classic SDP records](https://github.com/bluez/bluez/issues/963)
and [Apple device BLE service observations](https://darkmentor.com/Blue2thprint_slides_Kovah_Cut.pdf).

### Lock session on disconnect

With the ANCS plugin enabled, turn on **Lock session on disconnect** in the
device submenu of a bonded, trusted iPhone. The checkbox is off by default and
saved per phone. The applet asks logind to lock the user's active local graphical
session. The desktop handles the lock and reports its state through logind's
`LockedHint`.

A connection drop lasting two seconds can request a lock once both BLE
and Classic Bluetooth are down and no other enabled phone remains connected.
The same phone can unlock the session if the applet requested the lock and the
desktop confirmed it through `LockedHint`. Manual locks, suspend locks, and
locks already active when the applet starts still require normal unlock.
The applet cancels pending actions on suspend, resume, and Bluetooth
adapter power changes, and ignores disconnects it initiated.

When BlueZ reports disconnect reasons, the final link must have timed out.
Local, remote, authentication, suspend, unknown, and missing reasons are
ignored. On older BlueZ versions without the reason signal, an unexplained
drop can still lock the session, including a disconnect from the phone or
another app. A timeout indicates link loss, which can also result from
interference.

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
that ANCS session. Initial pre-existing notifications replayed by iOS at
subscription are skipped without fetching their contents, including those with
action flags. Notifications received while disconnected therefore do not generate
backlog popups. Subsequent live updates can display previously skipped
notifications. Silent, pre-existing, and modified events suppress sound.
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

Notifications with ANCS positive/negative action flags show buttons using the
labels supplied by iOS. Only advertised actions with nonempty labels are shown;
label responses are bounded to 256 bytes each. Clicking a button sends the
corresponding action to the phone once. Popup expiry and ordinary dismissal
affect only the desktop copy. Updated notifications replace the buttons, and
buttons from removed notifications or ended sessions cannot act on the phone.
Action failures are reported without retrying the command automatically.
ANCS does not provide arbitrary text replies. Friendly app-name lookup is not implemented.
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
