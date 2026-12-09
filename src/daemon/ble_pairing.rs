//! BLE-first ANCS pairing during normal adapter discoverability.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use super::autoconnect_advert::ANCS;
const LE_BEARER: &str = "org.bluez.Bearer.LE1";
const ADVERTISING: &str = "org.bluez.LEAdvertisingManager1";

pub(super) struct Alias {
    adapter: String,
    original: String,
    temporary: String,
    ready: Cell<bool>,
    restoring: Cell<bool>,
    last_owner: RefCell<String>,
}

pub(super) struct Pairing {
    owner: String,
    adapter: String,
    existing: BTreeSet<String>,
    incoming: RefCell<BTreeSet<String>>,
    target: RefCell<Option<String>>,
    requested: Cell<bool>,
    finishing: Cell<bool>,
}

impl App {
    pub(super) fn ble_pairing_name(&self, adapter: &str) -> Option<String> {
        self.ble_pairing
            .borrow()
            .as_ref()
            .filter(|p| !p.finishing.get() && p.adapter == adapter)
            .and_then(|_| {
                self.ble_pairing_alias
                    .borrow()
                    .as_ref()
                    .map(|a| a.temporary.clone())
            })
    }

    pub(super) fn ble_pairing_adapter(&self) -> Option<String> {
        self.ble_pairing
            .borrow()
            .as_ref()
            .filter(|p| !p.finishing.get())
            .map(|p| p.adapter.clone())
    }

    pub(super) fn ble_pairing_blocks(&self, device: &str, props: &Properties) -> bool {
        self.ble_pairing.borrow().as_ref().is_some_and(|p| {
            !p.existing.contains(device)
                && (p.target.borrow().as_deref() == Some(device)
                    || get::<Vec<String>>(props, "UUIDs")
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(ANCS)))
                && props
                    .get("Adapter")
                    .and_then(|v| v.get::<glib::variant::ObjectPath>())
                    .is_some_and(|a| a.as_str() == p.adapter)
        })
    }

    fn start_ble_pairing(self: &Rc<Self>, adapter: String, props: Properties) {
        let original = get::<String>(&props, "Alias");
        let alias = if original.ends_with(" BLE") {
            original.clone()
        } else {
            format!("{original} BLE")
        };
        let naming = Rc::new(Alias {
            adapter: get::<String>(&props, "Address"),
            original,
            temporary: alias.clone(),
            ready: Cell::new(false),
            restoring: Cell::new(false),
            last_owner: RefCell::new(String::new()),
        });
        let pairing = Rc::new(Pairing {
            owner: self.bluez_owner.borrow().clone(),
            adapter: adapter.clone(),
            existing: self
                .devices()
                .into_iter()
                .filter_map(|(path, props)| {
                    (get::<bool>(&props, "Connected")
                        || get::<bool>(&props, "Paired")
                        || get::<bool>(&props, "Bonded"))
                    .then_some(path)
                })
                .collect(),
            incoming: RefCell::new(BTreeSet::new()),
            target: RefCell::new(None),
            requested: Cell::new(false),
            finishing: Cell::new(false),
        });
        *self.ble_pairing.borrow_mut() = Some(pairing.clone());
        *self.ble_pairing_alias.borrow_mut() = Some(naming.clone());
        self.update_extensions();
        self.refresh();
        let app = self.clone();
        spawn(async move {
            let result = call(
                &app.system,
                &pairing.owner,
                &adapter,
                "org.freedesktop.DBus.Properties",
                "Set",
                (ADAPTER, "Alias", naming.temporary.clone().to_variant()).to_variant(),
            )
            .await;
            if app.ble_pairing_current(&pairing) {
                if let Err(error) = result {
                    app.end_ble_pairing(
                        Some(format!("Cannot set BLE pairing name: {error}")),
                        false,
                    );
                } else {
                    app.restart_ancs_advertisement(&adapter).await;
                }
            }
            Ok(())
        });
    }

    fn ble_pairing_current(&self, pairing: &Rc<Pairing>) -> bool {
        !pairing.finishing.get()
            && *self.bluez_owner.borrow() == pairing.owner
            && self
                .ble_pairing
                .borrow()
                .as_ref()
                .is_some_and(|p| Rc::ptr_eq(p, pairing))
    }

    pub(super) fn observe_ble_pairing(self: &Rc<Self>, path: &str, changed: &Properties) {
        let Some(pairing) = self.ble_pairing.borrow().clone() else {
            return;
        };
        if !self.ble_pairing_current(&pairing) || pairing.existing.contains(path) {
            return;
        }
        match changed.get("Connected").and_then(|v| v.get::<bool>()) {
            Some(true) => {
                pairing.incoming.borrow_mut().insert(path.into());
            }
            Some(false) => {
                pairing.incoming.borrow_mut().remove(path);
                if pairing.target.borrow().as_deref() == Some(path) {
                    self.end_ble_pairing(
                        Some("Device disconnected during BLE pairing".into()),
                        false,
                    );
                }
            }
            None => {}
        }
    }

    pub(super) fn update_ble_pairing(self: &Rc<Self>) {
        self.restore_ble_pairing_alias();
        let owner = self.bluez_owner.borrow().clone();
        let adapters: BTreeMap<_, _> = self
            .adapters()
            .into_iter()
            .filter(|(path, props)| {
                self.enabled("AuthAgent")
                    && (self.enabled("ANCS") || self.enabled("AMS"))
                    && get::<bool>(props, "Powered")
                    && get::<bool>(props, "Pairable")
                    && get::<bool>(props, "Discoverable")
                    && self.properties(path, ADVERTISING).is_some()
            })
            .collect();
        self.ble_pairing_seen
            .borrow_mut()
            .retain(|(previous, adapter)| previous == &owner && adapters.contains_key(adapter));
        if self.ble_pairing.borrow().is_none()
            && self.ble_pairing_alias.borrow().is_none()
            && !owner.is_empty()
        {
            if let Some((adapter, props)) = adapters.iter().find(|(adapter, _)| {
                !self
                    .ble_pairing_seen
                    .borrow()
                    .contains(&(owner.clone(), (*adapter).clone()))
            }) {
                self.ble_pairing_seen
                    .borrow_mut()
                    .insert((owner.clone(), adapter.clone()));
                self.start_ble_pairing(adapter.clone(), props.clone());
            }
        }

        let Some(pairing) = self.ble_pairing.borrow().clone() else {
            return;
        };
        if pairing.finishing.get() {
            return;
        }
        if owner != pairing.owner || !adapters.contains_key(&pairing.adapter) {
            self.end_ble_pairing(None, false);
            return;
        }
        let target = pairing.target.borrow().clone();
        if let Some(target) = target {
            let Some(props) = self
                .properties(&target, DEVICE)
                .filter(|p| get::<bool>(p, "Connected") && !get::<bool>(p, "Blocked"))
            else {
                self.end_ble_pairing(
                    Some("Device became unavailable during BLE pairing".into()),
                    false,
                );
                return;
            };
            if !pairing.requested.get()
                && get::<bool>(&props, "Paired")
                && get::<bool>(&props, "Bonded")
            {
                let bonded = self.le_bond_verified(&target, &props, &pairing.adapter);
                self.end_ble_pairing(
                    (!bonded).then(|| {
                        "Pairing completed, but an encrypted LE link could not be verified".into()
                    }),
                    bonded,
                );
            }
            return;
        }
        if !self.ancs_advertising_registered(&pairing.adapter) {
            return;
        }
        let incoming = pairing.incoming.borrow().clone();
        for path in incoming {
            let Some(props) = self.properties(&path, DEVICE) else {
                continue;
            };
            if !get::<bool>(&props, "Connected")
                || get::<bool>(&props, "Blocked")
                || !get::<Vec<String>>(&props, "UUIDs")
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(ANCS))
                || props
                    .get("Adapter")
                    .and_then(|v| v.get::<glib::variant::ObjectPath>())
                    .is_none_or(|a| a.as_str() != pairing.adapter)
            {
                continue;
            }
            let le = self
                .properties(&path, LE_BEARER)
                .is_some_and(|p| get::<bool>(&p, "Connected"))
                || get::<String>(&props, "AddressType") == "random"
                || kernel_le_connected(&pairing.adapter, &get::<String>(&props, "Address"), false)
                    .unwrap_or(false);
            if !le {
                continue;
            }
            *pairing.target.borrow_mut() = Some(path.clone());
            if get::<bool>(&props, "Paired")
                && get::<bool>(&props, "Bonded")
                && self.le_bond_verified(&path, &props, &pairing.adapter)
            {
                self.update_ble_pairing();
                return;
            }
            pairing.requested.set(true);
            let app = self.clone();
            spawn(async move {
                let result = app
                    .system
                    .call_future(
                        Some(&pairing.owner),
                        &path,
                        DEVICE,
                        "Pair",
                        Some(&().to_variant()),
                        None,
                        gio::DBusCallFlags::NONE,
                        60_000,
                    )
                    .await;
                if app.ble_pairing_current(&pairing) {
                    pairing.requested.set(false);
                    match result {
                        Ok(_) => app.update_ble_pairing(),
                        Err(error)
                            if [
                                "org.bluez.Error.InProgress",
                                "org.bluez.Error.AlreadyExists",
                            ]
                            .iter()
                            .any(|name| {
                                error
                                    .to_string()
                                    .starts_with(&format!("GDBus.Error:{name}:"))
                            }) =>
                        {
                            // An existing pairing belongs to its caller; only observe its result.
                            app.update_ble_pairing();
                        }
                        Err(error) => {
                            // A D-Bus timeout does not cancel BlueZ's pairing operation.
                            pairing
                                .requested
                                .set(error.matches(gio::IOErrorEnum::TimedOut));
                            app.end_ble_pairing(
                                Some(format!("BLE pairing failed: {error}")),
                                false,
                            );
                        }
                    }
                }
                Ok(())
            });
            return;
        }
    }

    fn le_bond_verified(&self, device: &str, props: &Properties, adapter: &str) -> bool {
        self.properties(device, LE_BEARER)
            .as_ref()
            .is_some_and(|p| {
                get::<bool>(p, "Connected") && get::<bool>(p, "Paired") && get::<bool>(p, "Bonded")
            })
            || kernel_le_connected(adapter, &get::<String>(props, "Address"), true).unwrap_or(false)
    }

    pub(super) fn end_ble_pairing(self: &Rc<Self>, error: Option<String>, success: bool) {
        let Some(pairing) = self.ble_pairing.borrow().clone() else {
            return;
        };
        if pairing.finishing.replace(true) {
            return;
        }
        let target = pairing.target.borrow().clone();
        if pairing.requested.get() {
            if let Some(path) = &target {
                self.cancel_pairing_for(path, false);
            }
        }
        let app = self.clone();
        spawn(async move {
            let mut error = error;
            if let Some(path) = target {
                if !success && pairing.requested.get() {
                    let _ = call(
                        &app.system,
                        &pairing.owner,
                        &path,
                        DEVICE,
                        "CancelPairing",
                        ().to_variant(),
                    )
                    .await;
                }
                if success && *app.bluez_owner.borrow() == pairing.owner {
                    if let Err(e) = call(
                        &app.system,
                        &pairing.owner,
                        &path,
                        "org.freedesktop.DBus.Properties",
                        "Set",
                        (DEVICE, "Trusted", true.to_variant()).to_variant(),
                    )
                    .await
                    {
                        error = Some(format!("Paired via BLE, but setting trust failed: {e}"));
                    }
                }
            }
            if app
                .ble_pairing
                .borrow()
                .as_ref()
                .is_some_and(|p| Rc::ptr_eq(p, &pairing))
            {
                app.ble_pairing.borrow_mut().take();
                if let Some(alias) = app.ble_pairing_alias.borrow().as_ref() {
                    alias.ready.set(true);
                }
                app.restore_ble_pairing_alias();
                app.update_extensions();
                app.update_autoconnect();
                app.refresh();
                if let Some(error) = error {
                    app.report(error);
                } else if success {
                    app.notify(
                        "Device paired via BLE",
                        "Allow notification sharing on the device if requested.",
                        "bluetooth-symbolic",
                    );
                }
            }
            Ok(())
        });
        self.refresh();
    }

    fn restore_ble_pairing_alias(self: &Rc<Self>) {
        let Some(alias) = self.ble_pairing_alias.borrow().clone() else {
            return;
        };
        let owner = self.bluez_owner.borrow().clone();
        if !alias.ready.get()
            || alias.restoring.get()
            || owner.is_empty()
            || *alias.last_owner.borrow() == owner
        {
            return;
        }
        let Some((path, _)) = self
            .adapters()
            .into_iter()
            .find(|(_, p)| get::<String>(p, "Address") == alias.adapter)
        else {
            return;
        };
        alias.restoring.set(true);
        *alias.last_owner.borrow_mut() = owner.clone();
        let app = self.clone();
        spawn(async move {
            let result: Result<()> = async {
                let reply = call(
                    &app.system,
                    &owner,
                    &path,
                    "org.freedesktop.DBus.Properties",
                    "Get",
                    (ADAPTER, "Alias").to_variant(),
                )
                .await?;
                let current = reply
                    .get::<(glib::Variant,)>()
                    .and_then(|(v,)| v.get::<String>())
                    .ok_or("Invalid adapter alias")?;
                // The original value can still be visible while the controller applies our name.
                if current == alias.temporary || current == alias.original {
                    call(
                        &app.system,
                        &owner,
                        &path,
                        "org.freedesktop.DBus.Properties",
                        "Set",
                        (ADAPTER, "Alias", alias.original.to_variant()).to_variant(),
                    )
                    .await?;
                }
                Ok(())
            }
            .await;
            alias.restoring.set(false);
            if *app.bluez_owner.borrow() == owner {
                if app
                    .ble_pairing_alias
                    .borrow()
                    .as_ref()
                    .is_some_and(|a| Rc::ptr_eq(a, &alias))
                {
                    app.ble_pairing_alias.borrow_mut().take();
                }
                if let Err(error) = result {
                    app.report(format!("Could not restore Bluetooth name: {error}"));
                }
                app.update_ble_pairing();
                app.refresh();
            } else {
                app.restore_ble_pairing_alias();
            }
            Ok(())
        });
    }

    pub(super) fn shutdown_ble_pairing(&self) {
        if let Some(pairing) = self.ble_pairing.borrow_mut().take() {
            pairing.finishing.set(true);
            if pairing.requested.get() {
                if let Some(path) = pairing.target.borrow().as_ref() {
                    let _ = self.system.call_sync(
                        Some(&pairing.owner),
                        path,
                        DEVICE,
                        "CancelPairing",
                        Some(&().to_variant()),
                        None,
                        gio::DBusCallFlags::NONE,
                        1000,
                        None::<&gio::Cancellable>,
                    );
                }
            }
        }
        if let Some(alias) = self.ble_pairing_alias.borrow_mut().take() {
            let owner = self.bluez_owner.borrow().clone();
            if !owner.is_empty() {
                if let Some((path, _)) = self
                    .adapters()
                    .into_iter()
                    .find(|(_, p)| get::<String>(p, "Address") == alias.adapter)
                {
                    if let Ok(reply) = self.system.call_sync(
                        Some(&owner),
                        &path,
                        "org.freedesktop.DBus.Properties",
                        "Get",
                        Some(&(ADAPTER, "Alias").to_variant()),
                        None,
                        gio::DBusCallFlags::NONE,
                        1000,
                        None::<&gio::Cancellable>,
                    ) {
                        let current = reply
                            .get::<(glib::Variant,)>()
                            .and_then(|(v,)| v.get::<String>());
                        if current
                            .as_deref()
                            .is_some_and(|n| n == alias.temporary || n == alias.original)
                        {
                            let _ = self.system.call_sync(
                                Some(&owner),
                                &path,
                                "org.freedesktop.DBus.Properties",
                                "Set",
                                Some(&(ADAPTER, "Alias", alias.original.to_variant()).to_variant()),
                                None,
                                gio::DBusCallFlags::NONE,
                                1000,
                                None::<&gio::Cancellable>,
                            );
                        }
                    }
                }
            }
        }
    }
}

// Linux HCIGETCONNLIST is a local, read-only query; it sends no radio probes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Connection {
    handle: u16,
    address: [u8; 6],
    kind: u8,
    outgoing: u8,
    state: u16,
    mode: u32,
}

fn kernel_le_connected(adapter: &str, remote: &str, encrypted: bool) -> std::io::Result<bool> {
    #[repr(C)]
    struct Connections {
        adapter: u16,
        count: u16,
        links: [Connection; 64],
    }
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid Bluetooth identity",
        )
    };
    let adapter = adapter
        .rsplit('/')
        .next()
        .and_then(|a| a.strip_prefix("hci"))
        .and_then(|a| a.parse::<u16>().ok())
        .ok_or_else(invalid)?;
    let remote = address(remote).ok_or_else(invalid)?;
    let mut bytes = [0; 6];
    for (out, part) in bytes.iter_mut().rev().zip(remote.split(':')) {
        *out = u8::from_str_radix(part, 16).map_err(|_| invalid())?;
    }
    let raw = unsafe { libc::socket(libc::AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 1) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut request = Connections {
        adapter,
        count: 64,
        links: [Connection::default(); 64],
    };
    if unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            libc::_IOR::<libc::c_int>(b'H' as _, 212),
            &mut request,
        )
    } < 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(request
        .links
        .iter()
        .take(usize::from(request.count).min(64))
        .any(|link| {
            link.address == bytes
                && link.kind == 0x80
                && link.state == 1
                && (!encrypted || link.mode & 4 != 0)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_connection_layout_and_invalid_inputs() {
        assert_eq!(std::mem::size_of::<Connection>(), 16);
        assert_eq!(std::mem::offset_of!(Connection, kind), 8);
        assert_eq!(std::mem::offset_of!(Connection, mode), 12);
        assert!(
            kernel_le_connected("/org/bluez/not-an-adapter", "01:23:45:67:89:AB", false).is_err()
        );
        assert!(kernel_le_connected("/org/bluez/hci0", "invalid", false).is_err());
    }
}
