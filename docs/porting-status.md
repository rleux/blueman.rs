# Blueman porting status

[Feature overview](../README.md) · [Development guide](development.md)

Source comparison as of 2026-11-16: blueman.rs at `590552e`, against the local
[Blueman checkout at `ec7c9d2`](https://github.com/blueman-project/blueman/tree/ec7c9d20c3a15c80854aa9f4f10a36f381894618).
This records known omissions and retained dependencies; it is not a complete
behavioral parity audit of every implemented plugin.

## Applet functionality not ported

| Original module | Missing functionality | Available alternative |
|---|---|---|
| `PulseAudioProfile` (class `AudioProfiles`) | Audio-profile selection in the tray, such as A2DP versus headset profiles. | Use the desktop audio mixer or the original device manager's audio-profile plugin. |
| `NetUsage` | Bluetooth network traffic counters, accumulated usage, and the statistics/reset dialog. | No equivalent in the Rust applet. |
| `PPPSupport` | Standalone RFCOMM/PPP dial-up networking through the Blueman mechanism. | NetworkManager/ModemManager DUN is implemented as `NMDUNSupport`. |
| `DhcpClient` | Standalone DHCP acquisition for Bluetooth PAN clients without NetworkManager. | NetworkManager PAN is implemented as `NMPANSupport`; Internet sharing also gets DHCP through NetworkManager. |

These are the four original applet modules absent from the Rust plugin list in
[`src/daemon/mod.rs`](../src/daemon/mod.rs). PAN and DUN support therefore remain
available through NetworkManager; their standalone fallback implementations are
missing.

## Framework and configuration differences

- **Python plugins:** the applet has a fixed set of Rust implementations. It does
  not discover or load third-party Python applet plugins.
- **Plugin configuration:** the Rust dialog provides enable/disable switches.
  The original generic per-plugin options UI, descriptions, and dependency/conflict
  management have not been reproduced in full.
- **Translations:** Rust-owned menus and dialogs currently use English. The
  original Python/gettext translation infrastructure was not ported.
- **Legacy NAP settings:** custom address, netmask, and DHCP-handler selection
  from the original mechanism-based sharing setup do not configure Rust sharing.
  The current implementation uses NetworkManager's shared IPv4 mode, which
  chooses the subnet and manages DHCP, DNS, and NAT. See
  [Internet sharing](networking.md#bluetooth-internet-sharing-pannap).

## Original programs retained as dependencies

| Component | Current use |
|---|---|
| `blueman-manager` | Device manager and its manager plugins, including device information and audio-profile selection. |
| `blueman-adapters` | Adapter preferences window. |
| `blueman-services` | Local Services/preferences window; legacy NAP settings have the limitation described above. |
| `blueman-sendto` | OBEX outgoing file chooser and transfer window. AirDrop uses the Rust flow separately. |
| `blueman-mechanism` | Privileged operations still used by the applet, including rfkill and RFCOMM handling. |

These programs are launched or called by the Rust applet; they have not been
rewritten in Rust. Their availability depends on the installed Blueman package.
Serial service discovery also uses BlueZ's `sdptool`.

## Validation scope

Ported behavior has unit and isolated D-Bus/GUI coverage, plus the hardware checks
recorded in the [device](device-extensions.md) and [networking](networking.md)
guides. That coverage does not establish complete compatibility with all upstream
plugins, device types, desktop environments, or configuration combinations.
