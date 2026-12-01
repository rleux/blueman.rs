# blueman.rs

A Rust Bluetooth applet with an embedded tray icon. One process manages devices,
pairing, transfers, protocol extensions, Internet sharing, and the tray menu.
It supports StatusNotifierItem/D-Bus menus with a GTK3 status icon fallback;
panel restarts preserve device sessions. Existing Blueman D-Bus APIs and
companion tools remain available.

## Features

- **Bluetooth management:** adapter power and discoverability, pairing dialogs,
  device connections, autoconnect, recent connections, and battery status.
- **File transfers:** per-device OBEX sending and incoming file delivery without
  overwriting existing files.
- **Edifier headphones:** listening modes, prompt volume, timers, and power
  controls. [Details](docs/device-extensions.md#edifier-headphone-controls).
- **Logitech mice:** read-only HID++ device information, settings, and battery
  queries. [Details](docs/device-extensions.md#logitech-mice-read-only).
- **iPhone integration:** AMS playback controls through MPRIS and ANCS desktop
  notifications, with BLE-first pairing for ANCS-capable devices during normal
  discoverability. Connection
  recovery remains experimental.
  [AMS](docs/device-extensions.md#apple-media-service-wip) ·
  [ANCS](docs/device-extensions.md#apple-notification-center-service).
- **AirPods:** battery reporting and model-specific noise controls. Work in
  progress; real hardware validation is still needed.
  [Details](docs/device-extensions.md#airpods-wip-hardware-untested).
- **Internet sharing:** host-wide Bluetooth PAN/NAP sharing through NetworkManager.
  [Details](docs/networking.md#bluetooth-internet-sharing-pannap).
- **AirDrop:** receive automatically into Downloads and send from a paired
  iPhone's submenu. Uses embedded Owly libraries; on the tested Intel adapter, AirDrop mode
  lets you choose concurrent AirDrop or exclusive mode with Wi-Fi restoration.
  [Details](docs/networking.md#airdrop-mode).
- **Device profiles:** update KDL descriptions without rebuilding the applet.
  [Profile reference](profiles/README.md).

## Documentation

- [Development guide](docs/development.md): build, install, run, tests,
  architecture, configuration, and profile database internals.
- [Device extensions](docs/device-extensions.md): supported controls, activation,
  protocol references, limitations, and device-specific checks.
- [Networking and AirDrop](docs/networking.md): sharing setup, radio service setup,
  command-line sessions, cleanup, and offline hardware tests.
- [Porting status](docs/porting-status.md): original Blueman features not ported
  and companion programs still required.

## License

GPL-3.0-or-later, matching Blueman. The tray behavior and protocol implementation
are derived from the Blueman project: https://github.com/blueman-project/blueman.
