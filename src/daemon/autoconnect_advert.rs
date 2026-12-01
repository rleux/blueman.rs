//! Invite bonded iPhones to initiate BLE; no availability scan or retry timer.
use super::*;

const MANAGER: &str = "org.bluez.LEAdvertisingManager1";
const XML: &str = r#"<node><interface name="org.bluez.LEAdvertisement1">
<method name="Release"/>
<property name="Type" type="s" access="read"/>
<property name="SolicitUUIDs" type="as" access="read"/>
<property name="Discoverable" type="b" access="read"/>
<property name="MinInterval" type="u" access="read"/>
<property name="MaxInterval" type="u" access="read"/>
<property name="LocalName" type="s" access="read"/>
<property name="Includes" type="as" access="read"/>
</interface></node>"#;

#[derive(Default)]
pub(super) struct Advertisements {
    current: RefCell<BTreeMap<String, Rc<Advertisement>>>,
    unavailable: RefCell<BTreeSet<String>>,
    slow: RefCell<BTreeSet<String>>,
    next: Cell<u64>,
}

struct Advertisement {
    bus: gio::DBusConnection,
    owner: String,
    adapter: String,
    path: String,
    export: RefCell<Option<gio::RegistrationId>>,
    registered: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    local_name: String,
}

fn property(name: &str, interval: u32) -> glib::Variant {
    match name {
        "Type" => "peripheral".to_variant(),
        "SolicitUUIDs" => vec!["7905f431-b5ce-4e99-a40f-4b1e122d00d0"].to_variant(),
        "Discoverable" => true.to_variant(),
        "MinInterval" | "MaxInterval" => interval.to_variant(),
        "Includes" => vec!["tx-power"].to_variant(),
        _ => ().to_variant(),
    }
}

impl Advertisement {
    fn unexport(&self) {
        if let Some(timer) = self.timer.borrow_mut().take() {
            timer.remove();
        }
        if let Some(id) = self.export.borrow_mut().take() {
            let _ = self.bus.unregister_object(id);
        }
    }

    async fn unregister(&self) {
        if let Some(timer) = self.timer.borrow_mut().take() {
            timer.remove();
        }
        if self.registered.replace(false) {
            let _ = call(
                &self.bus,
                &self.owner,
                &self.adapter,
                MANAGER,
                "UnregisterAdvertisement",
                (object_path(&self.path).expect("exported advertisement"),).to_variant(),
            )
            .await;
        }
        self.unexport();
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        self.unexport();
    }
}

impl App {
    pub(super) async fn restart_ancs_advertisement(self: &Rc<Self>, adapter: &str) {
        self.autoconnect_adverts.slow.borrow_mut().remove(adapter);
        let previous = self
            .autoconnect_adverts
            .current
            .borrow_mut()
            .remove(adapter);
        if let Some(previous) = previous {
            previous.unregister().await;
        }
        self.update_autoconnect_adverts();
    }

    fn ancs_advertising_name(&self, adapter: &str) -> String {
        let name = self.ble_pairing_name(adapter).unwrap_or_else(|| {
            self.properties(adapter, ADAPTER)
                .map(|props| get::<String>(&props, "Alias"))
                .unwrap_or_default()
        });
        // BlueZ puts LocalName in the 31-byte legacy scan response.
        if let Some(base) = name.strip_suffix(" BLE") {
            format!("{} BLE", &base[..base.floor_char_boundary(25)])
        } else {
            name[..name.floor_char_boundary(29)].to_owned()
        }
    }

    pub(super) fn ancs_advertising_registered(&self, adapter: &str) -> bool {
        self.autoconnect_adverts
            .current
            .borrow()
            .get(adapter)
            .is_some_and(|a| {
                a.registered.get() && a.local_name == self.ancs_advertising_name(adapter)
            })
    }

    pub(super) fn watch_autoconnect_resume(&self) {
        self.system.signal_subscribe(
            Some("org.freedesktop.login1"),
            Some("org.freedesktop.login1.Manager"),
            Some("PrepareForSleep"),
            Some("/org/freedesktop/login1"),
            None,
            gio::DBusSignalFlags::NONE,
            |_, _, _, _, _, args| {
                let Some((sleeping,)) = args.get::<(bool,)>() else {
                    return;
                };
                with_app(|app| {
                    app.proximity_lock.sleep_changed(sleeping);
                    if sleeping {
                        return;
                    }
                    // BlueZ can retain the registration while the controller loses its advert.
                    let adverts =
                        std::mem::take(&mut *app.autoconnect_adverts.current.borrow_mut());
                    app.autoconnect_adverts.slow.borrow_mut().clear();
                    spawn(async move {
                        for advert in adverts.into_values() {
                            advert.unregister().await;
                        }
                        app.update_autoconnect_adverts();
                        Ok(())
                    });
                });
            },
        );
    }

    pub(super) fn update_autoconnect_adverts(self: &Rc<Self>) {
        let owner = self.bluez_owner.borrow().clone();
        let mut wanted = BTreeSet::new();
        if self.enabled("AutoConnect") && !owner.is_empty() {
            for (device, _) in self
                .config("autoconnect")
                .value("services", Vec::<(String, String)>::new())
            {
                let Some((path, props)) = self.find_device(&device) else {
                    continue;
                };
                if !is_iphone(&props)
                    || !get::<bool>(&props, "Trusted")
                    || get::<bool>(&props, "Blocked")
                    || !self.autoconnect_allowed(&path, &props)
                {
                    continue;
                }
                if let Some(adapter) = props
                    .get("Adapter")
                    .and_then(|v| v.get::<glib::variant::ObjectPath>())
                    .filter(|p| {
                        self.properties(p.as_str(), ADAPTER)
                            .is_some_and(|p| get::<bool>(&p, "Powered"))
                    })
                {
                    wanted.insert(adapter.to_string());
                }
            }
        }
        if let Some(adapter) = self.ble_pairing_adapter() {
            wanted.insert(adapter);
        }
        let stale: Vec<_> = self
            .autoconnect_adverts
            .current
            .borrow()
            .iter()
            .filter(|(adapter, advert)| {
                !wanted.contains(*adapter)
                    || advert.owner != owner
                    || self.properties(adapter, MANAGER).is_none()
                    || advert.local_name != self.ancs_advertising_name(adapter)
            })
            .map(|(adapter, _)| adapter.clone())
            .collect();
        for adapter in stale {
            let advert = self
                .autoconnect_adverts
                .current
                .borrow_mut()
                .remove(&adapter);
            if let Some(advert) = advert {
                if advert.owner != owner {
                    self.autoconnect_adverts.slow.borrow_mut().remove(&adapter);
                }
                spawn(async move {
                    advert.unregister().await;
                    Ok(())
                });
            }
        }
        self.autoconnect_adverts
            .unavailable
            .borrow_mut()
            .retain(|adapter| wanted.contains(adapter));
        self.autoconnect_adverts
            .slow
            .borrow_mut()
            .retain(|adapter| wanted.contains(adapter));
        for adapter in wanted {
            if self
                .autoconnect_adverts
                .current
                .borrow()
                .contains_key(&adapter)
            {
                continue;
            }
            if self.properties(&adapter, MANAGER).is_none() {
                if self
                    .autoconnect_adverts
                    .unavailable
                    .borrow_mut()
                    .insert(adapter.clone())
                {
                    eprintln!("iPhone auto-connect: LE advertising is unavailable on {adapter}; no polling fallback.");
                }
                continue;
            }
            self.autoconnect_adverts
                .unavailable
                .borrow_mut()
                .remove(&adapter);
            let id = self.autoconnect_adverts.next.get().wrapping_add(1);
            self.autoconnect_adverts.next.set(id);
            let interval = if self.autoconnect_adverts.slow.borrow().contains(&adapter) {
                760
            } else {
                20
            };
            let local_name = self.ancs_advertising_name(&adapter);
            let advert = Rc::new(Advertisement {
                bus: self.system.clone(),
                owner: owner.clone(),
                adapter: adapter.clone(),
                path: format!("/org/blueman/autoconnect/advert{id}"),
                export: RefCell::new(None),
                registered: Cell::new(false),
                timer: RefCell::new(None),
                local_name: local_name.clone(),
            });
            let node = match gio::DBusNodeInfo::for_xml(XML) {
                Ok(node) => node,
                Err(error) => {
                    eprintln!("iPhone auto-connect: {error}");
                    continue;
                }
            };
            let bluez = owner.clone();
            let export = self.system.register_object(
                &advert.path,
                &node.interfaces()[0],
                move |_, sender, path, _, method, _, invocation| {
                    if sender != bluez || method != "Release" {
                        invocation.return_dbus_error(
                            "org.bluez.Error.Rejected",
                            "Only BlueZ may release this advertisement",
                        );
                        return;
                    }
                    with_app(|app| {
                        let mut released = None;
                        for advert in app.autoconnect_adverts.current.borrow().values() {
                            if advert.path == path && advert.owner == sender {
                                advert.registered.set(false);
                                released = Some(advert.adapter.clone());
                                eprintln!(
                                    "iPhone auto-connect: solicitation released on {}",
                                    advert.adapter
                                );
                            }
                        }
                        if let Some(adapter) = released {
                            if app.ble_pairing_adapter().as_deref() == Some(adapter.as_str()) {
                                app.autoconnect_adverts
                                    .current
                                    .borrow_mut()
                                    .remove(&adapter);
                                app.end_ble_pairing(
                                    Some("BLE pairing advertisement was released".into()),
                                    false,
                                );
                            }
                        }
                    });
                    invocation.return_value(Some(&().to_variant()));
                },
                move |_, _, _, _, name| {
                    if name == "LocalName" {
                        local_name.to_variant()
                    } else {
                        property(name, interval)
                    }
                },
                |_, _, _, _, _, _| false,
            );
            match export {
                Ok(id) => *advert.export.borrow_mut() = Some(id),
                Err(error) => {
                    eprintln!("iPhone auto-connect: export failed: {error}");
                    continue;
                }
            }
            self.autoconnect_adverts
                .current
                .borrow_mut()
                .insert(adapter.clone(), advert.clone());
            let app = self.clone();
            spawn(async move {
                let result = call(
                    &advert.bus,
                    &advert.owner,
                    &adapter,
                    MANAGER,
                    "RegisterAdvertisement",
                    (object_path(&advert.path)?, Properties::new()).to_variant(),
                )
                .await;
                let current = app
                    .autoconnect_adverts
                    .current
                    .borrow()
                    .get(&adapter)
                    .is_some_and(|a| Rc::ptr_eq(a, &advert));
                // Even a timed-out reply may have registered the advertisement.
                advert.registered.set(true);
                match result {
                    Ok(_) if current => {
                        eprintln!("iPhone auto-connect: ANCS solicitation registered on {adapter} ({interval} ms requested)");
                        app.update_ble_pairing();
                        if interval == 20 {
                            let path = advert.path.clone();
                            let weak = Rc::downgrade(&advert);
                            *advert.timer.borrow_mut() = Some(glib::timeout_add_local_once(
                                std::time::Duration::from_secs(30),
                                move || {
                                    if let Some(advert) = weak.upgrade() {
                                        advert.timer.borrow_mut().take();
                                    }
                                    with_app(|app| {
                                        let advert = app
                                            .autoconnect_adverts
                                            .current
                                            .borrow()
                                            .get(&adapter)
                                            .cloned();
                                        let Some(advert) = advert.filter(|a| a.path == path) else {
                                            return;
                                        };
                                        app.autoconnect_adverts
                                            .slow
                                            .borrow_mut()
                                            .insert(adapter.clone());
                                        app.autoconnect_adverts
                                            .current
                                            .borrow_mut()
                                            .remove(&adapter);
                                        spawn(async move {
                                            advert.unregister().await;
                                            app.update_autoconnect_adverts();
                                            Ok(())
                                        });
                                    });
                                },
                            ));
                        }
                    }
                    result => {
                        if let Err(error) = result {
                            eprintln!(
                                "iPhone auto-connect: solicitation registration failed: {error}"
                            );
                        }
                        if current && app.ble_pairing_adapter().as_deref() == Some(&adapter) {
                            app.end_ble_pairing(
                                Some("BLE pairing advertisement could not be registered".into()),
                                false,
                            );
                        }
                        advert.unregister().await;
                    }
                }
                Ok(())
            });
        }
    }

    pub(super) fn stop_autoconnect_adverts(&self) {
        for advert in
            std::mem::take(&mut *self.autoconnect_adverts.current.borrow_mut()).into_values()
        {
            if advert.registered.replace(false) {
                let _ = advert.bus.call_sync(
                    Some(&advert.owner),
                    &advert.adapter,
                    MANAGER,
                    "UnregisterAdvertisement",
                    Some(
                        &(object_path(&advert.path).expect("exported advertisement"),).to_variant(),
                    ),
                    None,
                    gio::DBusCallFlags::NONE,
                    1000,
                    None::<&gio::Cancellable>,
                );
            }
            advert.unexport();
        }
    }
}
