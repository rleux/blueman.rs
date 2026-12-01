Vendored from https://github.com/t4t5/owly at d1eff8effcbadbe0c6d057e8de9c53e49440c205.

MIT licensed, see LICENSE. Local changes use the blueman.rs radio bus name and recovery directory. Configuration remains in /etc/owly for compatibility with existing installations.

Production source and in-source unit tests are included. Upstream integration tests and capture fixtures are omitted. Discovery in src/daemon/airdrop/discovery.rs is adapted from owly-cli. The applet owns Bluetooth advertising.

The radio and lease libraries use zbus with async-io to preserve the GTK applet’s existing D-Bus executor when Cargo unifies features.

The lease service retains its Tokio runtime handle for capability probing invoked from zbus’s async-io executor.
