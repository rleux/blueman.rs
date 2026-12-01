use super::*;

const SERVER: &str = "org.bluez.NetworkServer1";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";

#[derive(Clone, PartialEq)]
struct Target {
    wanted: bool,
    bluez: String,
    nm: String,
    adapters: Vec<String>,
    revision: u64,
}

#[derive(Clone)]
struct Seed {
    owner: String,
    profile: glib::variant::ObjectPath,
}

#[derive(Clone)]
struct Bridge {
    owner: String,
    active: glib::variant::ObjectPath,
    ready: bool,
}

pub(in crate::daemon) struct Sharing {
    pub(in crate::daemon) registered: RefCell<BTreeMap<String, String>>,
    pub(in crate::daemon) revision: Cell<u64>,
    nm_owner: RefCell<String>,
    bridge: RefCell<Option<Bridge>>,
    seed: RefCell<Option<Seed>>,
    target: RefCell<Option<Target>>,
    running: Cell<bool>,
    dirty: Cell<bool>,
    failed: Cell<bool>,
    stopped: Cell<bool>,
    error: RefCell<Option<String>>,
    interface: String,
}

impl Default for Sharing {
    fn default() -> Self {
        Self {
            registered: RefCell::default(),
            revision: Cell::default(),
            nm_owner: RefCell::default(),
            bridge: RefCell::default(),
            seed: RefCell::default(),
            target: RefCell::default(),
            running: Cell::new(false),
            dirty: Cell::new(false),
            failed: Cell::new(false),
            stopped: Cell::new(false),
            error: RefCell::default(),
            // A private interface name avoids taking over an existing user bridge.
            interface: format!("btpan{}", &glib::uuid_string_random()[..8]),
        }
    }
}

fn shared_profile(interface: &str) -> ConnectionSettings {
    HashMap::from([
        (
            "connection".into(),
            HashMap::from([
                ("type".into(), "bridge".to_variant()),
                ("id".into(), "Bluetooth bridge".to_variant()),
                ("uuid".into(), glib::uuid_string_random().to_variant()),
                ("interface-name".into(), interface.to_variant()),
                ("autoconnect".into(), false.to_variant()),
            ]),
        ),
        (
            "bridge".into(),
            HashMap::from([("stp".into(), false.to_variant())]),
        ),
        (
            "ipv4".into(),
            HashMap::from([
                ("method".into(), "shared".to_variant()),
                ("never-default".into(), true.to_variant()),
                ("may-fail".into(), false.to_variant()),
            ]),
        ),
        (
            "ipv6".into(),
            HashMap::from([("method".into(), "disabled".to_variant())]),
        ),
    ])
}

fn already_gone(error: &dyn std::fmt::Display) -> bool {
    let error = error.to_string();
    [
        "org.freedesktop.DBus.Error.NameHasNoOwner",
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.bluez.Error.DoesNotExist",
        "org.freedesktop.NetworkManager.ConnectionNotActive",
        "org.freedesktop.NetworkManager.UnknownConnection",
    ]
    .iter()
    .any(|name| error.contains(name))
}

impl App {
    fn sharing_target(&self) -> Target {
        let sharing = &self.sharing;
        let wanted = self.enabled("Networking")
            && self.config("network").value("nap-enable", false)
            && !sharing.stopped.get();
        let bluez = self.bluez_owner.borrow().clone();
        let nm = sharing.nm_owner.borrow().clone();
        let adapters = if wanted && !sharing.failed.get() && !bluez.is_empty() && !nm.is_empty() {
            self.adapters()
                .into_iter()
                .filter(|(path, props)| {
                    get::<bool>(props, "Powered") && self.properties(path, SERVER).is_some()
                })
                .map(|(path, _)| path)
                .collect()
        } else {
            vec![]
        };
        Target {
            wanted,
            bluez,
            nm,
            adapters,
            revision: sharing.revision.get(),
        }
    }

    pub(in crate::daemon) fn reset_network_error(&self) {
        self.sharing.failed.set(false);
        self.sharing.error.borrow_mut().take();
        self.sharing
            .revision
            .set(self.sharing.revision.get().wrapping_add(1));
    }

    pub(in crate::daemon) fn set_network_sharing(self: &Rc<Self>, enabled: bool) -> Result<()> {
        if !self.enabled("Networking") {
            return Err("Networking plugin is disabled".into());
        }
        self.config("network")
            .set("nap-enable", &enabled.to_variant())?;
        self.reset_network_error();
        self.update_network();
        self.refresh();
        Ok(())
    }

    pub(in crate::daemon) fn update_network(self: &Rc<Self>) {
        let sharing = &self.sharing;
        if sharing.stopped.get() {
            return;
        }
        let target = self.sharing_target();
        if sharing.target.borrow().as_ref() == Some(&target) {
            return;
        }
        *sharing.target.borrow_mut() = Some(target);
        sharing.dirty.set(true);
        if sharing.running.replace(true) {
            return;
        }
        self.refresh();
        let app = self.clone();
        spawn(async move {
            loop {
                app.sharing.dirty.set(false);
                let target = app.sharing_target();
                let result = app.reconcile_sharing(&target).await;
                if app.sharing.stopped.get() {
                    break;
                }
                // A changed request is reconciled serially; stale replies never start a server.
                if app.sharing_target() != target {
                    continue;
                }
                if let Err(error) = result {
                    app.sharing.failed.set(true);
                    *app.sharing.error.borrow_mut() = Some(error.to_string());
                    app.report(error);
                    if let Err(error) = app.clear_sharing().await {
                        *app.sharing.error.borrow_mut() =
                            Some(format!("Sharing cleanup failed: {error}"));
                        app.report(error);
                    }
                    *app.sharing.target.borrow_mut() = Some(app.sharing_target());
                }
                if !app.sharing.dirty.get() {
                    break;
                }
            }
            app.sharing.running.set(false);
            app.refresh();
            Ok(())
        });
    }

    async fn unregister_nap(&self, path: &str, owner: &str) -> Result<()> {
        match call(
            &self.system,
            owner,
            path,
            SERVER,
            "Unregister",
            ("nap",).to_variant(),
        )
        .await
        {
            Ok(_) => {}
            Err(error) if already_gone(&error) => {}
            Err(error) => return Err(error),
        }
        self.sharing.registered.borrow_mut().remove(path);
        Ok(())
    }

    async fn remove_bridge_seed(&self) -> Result<()> {
        let seed = self.sharing.seed.borrow().clone();
        if let Some(seed) = seed {
            match call(
                &self.system,
                &seed.owner,
                seed.profile.as_str(),
                "org.freedesktop.NetworkManager.Settings.Connection",
                "Delete",
                ().to_variant(),
            )
            .await
            {
                Ok(_) => {}
                Err(error) if already_gone(&error) => {}
                Err(error) => return Err(error),
            }
            self.sharing.seed.borrow_mut().take();
        }
        Ok(())
    }

    async fn bridge_device(&self, target: &Target) -> Result<glib::variant::ObjectPath> {
        futures_lite::future::race(
            async {
                loop {
                    if self.sharing_target() != *target {
                        return Err("Bluetooth sharing request changed".into());
                    }
                    let reply = call(
                        &self.system,
                        &target.nm,
                        NM_PATH,
                        NM,
                        "GetAllDevices",
                        ().to_variant(),
                    )
                    .await?;
                    let paths = reply
                        .child_value(0)
                        .get::<Vec<glib::variant::ObjectPath>>()
                        .ok_or("Invalid NetworkManager device list")?;
                    for path in paths {
                        let reply = call(
                            &self.system,
                            &target.nm,
                            path.as_str(),
                            "org.freedesktop.DBus.Properties",
                            "GetAll",
                            ("org.freedesktop.NetworkManager.Device",).to_variant(),
                        )
                        .await?;
                        let props = reply
                            .child_value(0)
                            .get::<Properties>()
                            .ok_or("Invalid NetworkManager device")?;
                        if get::<String>(&props, "Interface") == self.sharing.interface
                            && get::<u32>(&props, "DeviceType") == 13
                        {
                            return Ok(path);
                        }
                    }
                    glib::timeout_future(std::time::Duration::from_millis(50)).await;
                }
            },
            async {
                glib::timeout_future_seconds(5).await;
                Err("NetworkManager did not create the Bluetooth sharing bridge device".into())
            },
        )
        .await
    }

    async fn remove_shared_bridge(&self) -> Result<()> {
        let bridge = self.sharing.bridge.borrow().clone();
        if let Some(bridge) = bridge {
            if let Some(current) = self.sharing.bridge.borrow_mut().as_mut() {
                current.ready = false;
            }
            match call(
                &self.system,
                &bridge.owner,
                NM_PATH,
                NM,
                "DeactivateConnection",
                (&bridge.active,).to_variant(),
            )
            .await
            {
                Ok(_) => {}
                Err(error) if already_gone(&error) => {}
                Err(error) => return Err(error),
            }
            self.sharing.bridge.borrow_mut().take();
        }
        self.remove_bridge_seed().await
    }

    async fn clear_sharing(&self) -> Result<()> {
        let registered = self.sharing.registered.borrow().clone();
        let mut error = None;
        for (path, owner) in registered {
            if let Err(e) = self.unregister_nap(&path, &owner).await {
                error = Some(e);
            }
        }
        // Remove DHCP/NAT even when a daemon refuses to unregister its SDP record.
        if let Err(e) = self.remove_shared_bridge().await {
            error = Some(e);
        }
        error.map_or(Ok(()), Err)
    }

    async fn reconcile_sharing(&self, target: &Target) -> Result<()> {
        let registered = self.sharing.registered.borrow().clone();
        for (path, owner) in registered {
            if owner != target.bluez || !target.adapters.contains(&path) {
                self.unregister_nap(&path, &owner).await?;
            }
        }
        if target.adapters.is_empty() {
            return self.remove_shared_bridge().await;
        }
        if self
            .sharing
            .bridge
            .borrow()
            .as_ref()
            .is_some_and(|bridge| bridge.owner != target.nm)
        {
            self.remove_shared_bridge().await?;
        }
        if self.sharing.bridge.borrow().is_none() {
            self.remove_bridge_seed().await?;
            // NM needs a stored bridge profile to create an unrealized device placeholder.
            // shortcut: a crash here can leave an inactive in-memory seed; clean stale seeds on startup if observed.
            let mut seed = shared_profile(&self.sharing.interface);
            seed.get_mut("connection")
                .unwrap()
                .insert("id".into(), "blueman.rs bridge setup".to_variant());
            seed.get_mut("ipv4")
                .unwrap()
                .insert("method".into(), "disabled".to_variant());
            let reply = call(
                &self.system,
                &target.nm,
                NM_SETTINGS,
                "org.freedesktop.NetworkManager.Settings",
                "AddConnectionUnsaved",
                (seed,).to_variant(),
            )
            .await?;
            let profile = reply
                .child_value(0)
                .get::<glib::variant::ObjectPath>()
                .ok_or("Invalid NetworkManager bridge setup profile")?;
            *self.sharing.seed.borrow_mut() = Some(Seed {
                owner: target.nm.clone(),
                profile,
            });
            let device = self.bridge_device(target).await?;
            let options = Properties::from([
                ("persist".into(), "volatile".to_variant()),
                ("bind-activation".into(), "dbus-client".to_variant()),
            ]);
            let reply = call(
                &self.system,
                &target.nm,
                NM_PATH,
                NM,
                "AddAndActivateConnection2",
                (
                    shared_profile(&self.sharing.interface),
                    device,
                    object_path("/")?,
                    options,
                )
                    .to_variant(),
            )
            .await?;
            let (_, active, _) = reply
                .get::<(
                    glib::variant::ObjectPath,
                    glib::variant::ObjectPath,
                    Properties,
                )>()
                .ok_or("Invalid NetworkManager sharing response")?;
            *self.sharing.bridge.borrow_mut() = Some(Bridge {
                owner: target.nm.clone(),
                active,
                ready: false,
            });
            self.remove_bridge_seed().await?;
        }
        let bridge = self.sharing.bridge.borrow().as_ref().unwrap().clone();
        if !bridge.ready {
            futures_lite::future::race(
                self.wait_nm_active_on(&bridge.owner, bridge.active.as_str()),
                async {
                    while self.sharing_target() == *target && !self.sharing.stopped.get() {
                        glib::timeout_future(std::time::Duration::from_millis(100)).await;
                    }
                    Err("Bluetooth sharing request changed".into())
                },
            )
            .await?;
            if let Some(bridge) = self.sharing.bridge.borrow_mut().as_mut() {
                bridge.ready = true;
            }
        }
        for path in &target.adapters {
            if self.sharing_target() != *target {
                return Ok(());
            }
            if self.sharing.registered.borrow().get(path) == Some(&target.bluez) {
                continue;
            }
            call(
                &self.system,
                &target.bluez,
                path,
                SERVER,
                "Register",
                ("nap", &self.sharing.interface).to_variant(),
            )
            .await?;
            if self.sharing_target() != *target {
                // Record ownership first so failed cleanup can be retried safely.
                self.sharing
                    .registered
                    .borrow_mut()
                    .insert(path.clone(), target.bluez.clone());
                self.unregister_nap(path, &target.bluez).await?;
                return Ok(());
            }
            self.sharing
                .registered
                .borrow_mut()
                .insert(path.clone(), target.bluez.clone());
        }
        Ok(())
    }

    pub(in crate::daemon) fn network_sharing_row(&self) -> Row {
        let sharing = &self.sharing;
        let wanted = self.config("network").value("nap-enable", false);
        let mut row = Row::new(
            75 << 8,
            "Share Internet",
            "network-transmit-receive-symbolic",
            Action::NetworkSharing(!wanted),
        );
        row.toggle_type = Some("checkmark");
        row.toggle_state = Some(wanted);
        let error = sharing.error.borrow();
        let status = if let Some(error) = error.as_ref() {
            format!("Sharing failed: {error}")
        } else if sharing.running.get() {
            "Updating Bluetooth sharing…".into()
        } else if !sharing.registered.borrow().is_empty() {
            format!(
                "Sharing on {} Bluetooth adapter(s)",
                sharing.registered.borrow().len()
            )
        } else if !wanted {
            "Sharing is off".into()
        } else if sharing.nm_owner.borrow().is_empty() {
            "Waiting for NetworkManager".into()
        } else {
            "Waiting for a powered Bluetooth adapter".into()
        };
        row.tooltip = Some(format!(
            "Share this computer's Internet connection with Bluetooth PAN clients.\n{status}{}",
            if error.is_some() {
                "\nToggle sharing off and on to retry."
            } else {
                ""
            },
        ));
        row
    }

    pub(in crate::daemon) fn watch_network(self: &Rc<Self>) {
        gio::bus_watch_name_on_connection(
            &self.system,
            NM,
            gio::BusNameWatcherFlags::NONE,
            |_, _, owner| {
                with_app(|app| {
                    *app.sharing.nm_owner.borrow_mut() = owner.into();
                    app.reset_network_error();
                    app.update_network();
                    app.refresh();
                })
            },
            |_, _| {
                with_app(|app| {
                    app.sharing.nm_owner.borrow_mut().clear();
                    app.update_network();
                    app.refresh();
                })
            },
        );
        self.system.signal_subscribe(
            Some(NM),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            None,
            Some(ACTIVE),
            gio::DBusSignalFlags::NONE,
            |_, sender, path, _, _, args| {
                with_app(|app| {
                    let Some((_, props, _)) = args.get::<(String, Properties, Vec<String>)>()
                    else {
                        return;
                    };
                    if get::<u32>(&props, "State") != 4 {
                        return;
                    }
                    let matches = app.sharing.bridge.borrow().as_ref().is_some_and(|bridge| {
                        bridge.ready && bridge.owner == sender && bridge.active.as_str() == path
                    });
                    if matches {
                        app.sharing.failed.set(true);
                        *app.sharing.error.borrow_mut() =
                            Some("NetworkManager stopped the shared connection".into());
                        app.update_network();
                        app.refresh();
                    }
                })
            },
        );
    }

    pub(in crate::daemon) fn stop_network_sharing(&self) {
        self.sharing.stopped.set(true);
        for (path, owner) in self.sharing.registered.borrow().iter() {
            let _ = self.system.call_sync(
                Some(owner),
                path,
                SERVER,
                "Unregister",
                Some(&("nap",).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1000,
                None::<&gio::Cancellable>,
            );
        }
        if let Some(bridge) = self.sharing.bridge.borrow().as_ref() {
            let _ = self.system.call_sync(
                Some(&bridge.owner),
                NM_PATH,
                NM,
                "DeactivateConnection",
                Some(&(&bridge.active,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1000,
                None::<&gio::Cancellable>,
            );
        }
        if let Some(seed) = self.sharing.seed.borrow().as_ref() {
            let _ = self.system.call_sync(
                Some(&seed.owner),
                seed.profile.as_str(),
                "org.freedesktop.NetworkManager.Settings.Connection",
                "Delete",
                Some(&().to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1000,
                None::<&gio::Cancellable>,
            );
        }
        // BlueZ unregisters on bus disconnect; NM's dbus-client binding also covers crashes.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bridge_shares_ipv4_without_autoconnect_or_default_route() {
        let settings = shared_profile("btpan12345678");
        assert_eq!(get::<String>(&settings["connection"], "type"), "bridge");
        assert_eq!(
            get::<String>(&settings["connection"], "interface-name"),
            "btpan12345678"
        );
        assert!(!get::<bool>(&settings["connection"], "autoconnect"));
        assert_eq!(get::<String>(&settings["ipv4"], "method"), "shared");
        assert!(get::<bool>(&settings["ipv4"], "never-default"));
        assert!(!get::<bool>(&settings["ipv4"], "may-fail"));
        assert_eq!(get::<String>(&settings["ipv6"], "method"), "disabled");
        assert!(!get::<bool>(&settings["bridge"], "stp"));
    }
}
