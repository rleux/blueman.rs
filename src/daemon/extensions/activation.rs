use super::*;
use futures_channel::oneshot;
use std::{rc::Weak, time::Duration};

type Completion = std::result::Result<(), String>;

#[derive(Default)]
pub(super) struct Activation {
    pending: RefCell<BTreeMap<(String, String), Weak<Flight>>>,
}

#[derive(Default)]
struct Flight {
    waiters: RefCell<Vec<oneshot::Sender<Completion>>>,
    result: RefCell<Option<Completion>>,
}

pub(super) fn transient(error: &str) -> bool {
    error == "GDBus.Error:org.bluez.Error.Failed: Not connected"
        || error.starts_with("GDBus.Error:org.bluez.Error.NotConnected:")
        || error.starts_with("GDBus.Error:org.bluez.Error.InProgress:")
        || (error.starts_with("GDBus.Error:org.bluez.Error.Failed:")
            && error.contains("Operation already in progress"))
}

impl App {
    pub(super) fn gatt_notifying(&self, path: &str) -> bool {
        self.properties(path, "org.bluez.GattCharacteristic1")
            .is_some_and(|props| get::<bool>(&props, "Notifying"))
    }

    fn gatt_eligible(&self, device: &str, owner: &str) -> bool {
        *self.bluez_owner.borrow() == owner
            && self.properties(device, DEVICE).is_some_and(|props| {
                get::<bool>(&props, "Connected")
                    && !get::<bool>(&props, "Blocked")
                    && (get::<bool>(&props, "Paired") || get::<bool>(&props, "Trusted"))
                    && props
                        .get("Adapter")
                        .and_then(|v| v.get::<glib::variant::ObjectPath>())
                        .and_then(|path| self.properties(path.as_str(), ADAPTER))
                        .is_some_and(|adapter| get::<bool>(&adapter, "Powered"))
            })
    }

    pub(super) async fn subscribe_gatt<R>(
        self: &Rc<Self>,
        device: &str,
        alive: &Cell<bool>,
        link: &GattSession<R>,
    ) -> Result<()> {
        let valid = || alive.get() && self.gatt_eligible(device, &link.owner);
        if !valid() {
            return Err("BLE activation was cancelled".into());
        }
        if let Err(error) = link.subscribe(&self.system).await {
            if !transient(&error.to_string()) {
                return Err(error);
            }
        }
        if self.gatt_notifying(&link.rx) && valid() {
            return Ok(());
        }
        // On dual-mode phones the first Connect can resolve Classic profiles only.
        // A second Connect selects LE. Neither Connected nor ServicesResolved proves ATT works.
        for _ in 0..3 {
            if !valid() {
                return Err("BLE activation was cancelled".into());
            }
            self.activate_gatt(device, &link.owner, alive).await?;
            for _ in 0..5 {
                if !valid() {
                    return Err("BLE activation was cancelled".into());
                }
                // StartNotify can succeed while disconnected, or lose its queued registration.
                // Reissue it after connection so permission failures are reported to the caller.
                if let Err(error) = link.resubscribe(&self.system).await {
                    if !transient(&error.to_string()) {
                        return Err(error);
                    }
                }
                if !valid() {
                    return Err("BLE activation was cancelled".into());
                }
                if self.gatt_notifying(&link.rx) {
                    return Ok(());
                }
                glib::timeout_future(Duration::from_millis(200)).await;
            }
        }
        Err(
            "BLE notification subscription did not become active; unlock the iPhone and retry"
                .into(),
        )
    }

    pub(super) async fn activate_gatt_service(
        self: &Rc<Self>,
        device: &str,
        plugin: &str,
        uuid: &str,
    ) -> Result<()> {
        let owner = self.bluez_owner.borrow().clone();
        let known = self.properties(device, DEVICE).is_some_and(|props| {
            get::<Vec<String>>(&props, "UUIDs")
                .iter()
                .any(|value| value.eq_ignore_ascii_case(uuid))
        });
        if !known || !self.enabled(plugin) {
            return Err("Device extension is unavailable".into());
        }
        let alive = Cell::new(true);
        for _ in 0..2 {
            if !self.enabled(plugin) {
                return Err("BLE activation was cancelled".into());
            }
            futures_lite::future::race(self.activate_gatt(device, &owner, &alive), async {
                loop {
                    if !self.enabled(plugin) {
                        return Err("BLE activation was cancelled".into());
                    }
                    glib::timeout_future(Duration::from_millis(100)).await;
                }
            })
            .await?;
            self.update_extensions();
            glib::timeout_future(Duration::from_millis(200)).await;
            let prefix = format!("{device}/");
            if self.objects.borrow().iter().any(|(path, interfaces)| {
                path.starts_with(&prefix)
                    && interfaces
                        .get("org.bluez.GattCharacteristic1")
                        .is_some_and(|props| get::<bool>(props, "Notifying"))
            }) {
                return Ok(());
            }
        }
        Err("BLE services are not active; unlock the iPhone and retry".into())
    }

    async fn activate_gatt(
        self: &Rc<Self>,
        device: &str,
        owner: &str,
        alive: &Cell<bool>,
    ) -> Result<()> {
        let (sender, receiver) = oneshot::channel();
        let (flight, start) = {
            let mut pending = self.extensions.activation.pending.borrow_mut();
            pending.retain(|_, flight| flight.strong_count() > 0);
            let key = (owner.to_string(), device.to_string());
            if let Some(flight) = pending.get(&key).and_then(Weak::upgrade) {
                (flight, false)
            } else {
                let flight = Rc::new(Flight::default());
                pending.insert(key, Rc::downgrade(&flight));
                (flight, true)
            }
        };
        if let Some(result) = flight.result.borrow().clone() {
            let _ = sender.send(result);
        } else {
            flight.waiters.borrow_mut().push(sender);
        }
        if start {
            let app = self.clone();
            let device = device.to_string();
            let owner = owner.to_string();
            let flight = flight.clone();
            spawn(async move {
                let result = app
                    .connect_gatt(&device, &owner, &flight)
                    .await
                    .map_err(|e| e.to_string());
                *flight.result.borrow_mut() = Some(result.clone());
                for waiter in flight.waiters.borrow_mut().drain(..) {
                    let _ = waiter.send(result.clone());
                }
                Ok(())
            });
        }
        futures_lite::future::race(
            async {
                receiver
                    .await
                    .map_err(|_| "BLE activation stopped")?
                    .map_err(Into::into)
            },
            async {
                loop {
                    if !alive.get() || !self.gatt_eligible(device, owner) {
                        return Err("BLE activation was cancelled".into());
                    }
                    glib::timeout_future(Duration::from_millis(100)).await;
                }
            },
        )
        .await
    }

    async fn connect_gatt(&self, device: &str, owner: &str, flight: &Flight) -> Result<()> {
        let needed = || {
            self.gatt_eligible(device, owner)
                && flight.waiters.borrow().iter().any(|w| !w.is_canceled())
        };
        if !needed() {
            return Err("BLE activation was cancelled".into());
        }
        let adapter = self
            .properties(device, DEVICE)
            .and_then(|props| {
                props
                    .get("Adapter")
                    .and_then(|v| v.get::<glib::variant::ObjectPath>())
            })
            .ok_or("BLE adapter is unavailable")?;
        let address =
            gio::dbus_address_get_for_bus_sync(gio::BusType::System, None::<&gio::Cancellable>)?;
        // Each recovery owns its discovery session so filters and StopDiscovery cannot
        // disturb another application or another device's activation.
        let scanner = gio::DBusConnection::for_address_future(
            &address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
        )
        .await?;
        let result: Result<()> = async {
            call(
                &scanner,
                owner,
                adapter.as_str(),
                ADAPTER,
                "SetDiscoveryFilter",
                (HashMap::from([("Transport", "le".to_variant())]),).to_variant(),
            )
            .await?;
            call(
                &scanner,
                owner,
                adapter.as_str(),
                ADAPTER,
                "StartDiscovery",
                ().to_variant(),
            )
            .await?;
            let result = futures_lite::future::race(
                async {
                    glib::timeout_future(Duration::from_millis(500)).await;
                    if !needed() {
                        return Err("BLE activation was cancelled".into());
                    }
                    match self.connections.connect(self, device, ALL_PROFILES).await {
                        Err(error) if transient(&error.to_string()) => {
                            glib::timeout_future(Duration::from_millis(500)).await;
                            Ok(())
                        }
                        result => result,
                    }
                },
                async {
                    loop {
                        if !needed() {
                            return Err("BLE activation was cancelled".into());
                        }
                        glib::timeout_future(Duration::from_millis(100)).await;
                    }
                },
            )
            .await;
            let _ = call(
                &scanner,
                owner,
                adapter.as_str(),
                ADAPTER,
                "StopDiscovery",
                ().to_variant(),
            )
            .await;
            result
        }
        .await;
        let _ = scanner.close_future().await;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_connection_and_busy_errors_trigger_activation() {
        assert!(transient(
            "GDBus.Error:org.bluez.Error.Failed: Not connected"
        ));
        assert!(transient(
            "GDBus.Error:org.bluez.Error.NotConnected: Not Connected"
        ));
        assert!(transient(
            "GDBus.Error:org.bluez.Error.Failed: Operation already in progress"
        ));
        assert!(!transient(
            "GDBus.Error:org.bluez.Error.NotAuthorized: Not connected"
        ));
        assert!(!transient(
            "GDBus.Error:org.bluez.Error.Failed: Other error"
        ));
    }
}
