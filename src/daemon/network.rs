use super::*;

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_SETTINGS: &str = "/org/freedesktop/NetworkManager/Settings";
type ConnectionSettings = HashMap<String, Properties>;

impl App {
    pub async fn connect_service(self: &Rc<Self>, path: &str, uuid: &str) -> Result<()> {
        let device = self
            .properties(path, DEVICE)
            .ok_or("unknown Bluetooth device")?;
        let uuid = uuid.to_ascii_lowercase();
        if uuid != ALL_PROFILES && short_uuid(&uuid).is_none() {
            return Err("unsupported service UUID".into());
        }
        self.remember_connection(path, &device, &uuid)?;
        match short_uuid(&uuid) {
            Some(0x1115..=0x1117) if self.enabled("NMPANSupport") => {
                self.nm_connect(&device, false).await?
            }
            Some(0x1103) if self.enabled("NMDUNSupport") => self.nm_connect(&device, true).await?,
            Some(0x1101) if self.enabled("SerialManager") => {
                self.serial_connect(path, &device, &uuid).await?
            }
            Some(0x1115..=0x1117) => {
                call(
                    &self.system,
                    "org.bluez",
                    path,
                    "org.bluez.Network1",
                    "Connect",
                    (&uuid,).to_variant(),
                )
                .await?;
            }
            _ if uuid == ALL_PROFILES => {
                call(
                    &self.system,
                    "org.bluez",
                    path,
                    DEVICE,
                    "Connect",
                    ().to_variant(),
                )
                .await?;
            }
            _ => {
                call(
                    &self.system,
                    "org.bluez",
                    path,
                    DEVICE,
                    "ConnectProfile",
                    (&uuid,).to_variant(),
                )
                .await?;
            }
        }
        Ok(())
    }

    pub async fn disconnect_service(
        self: &Rc<Self>,
        path: &str,
        uuid: &str,
        port: i16,
    ) -> Result<()> {
        let device = self
            .properties(path, DEVICE)
            .ok_or("unknown Bluetooth device")?;
        match short_uuid(uuid) {
            Some(0x1115..=0x1117) if self.enabled("NMPANSupport") => {
                self.nm_disconnect(&device).await?
            }
            Some(0x1103) if self.enabled("NMDUNSupport") => self.nm_disconnect(&device).await?,
            Some(0x1101) if self.enabled("SerialManager") => self.serial_disconnect(port).await?,
            Some(0x1115..=0x1117) => {
                call(
                    &self.system,
                    "org.bluez",
                    path,
                    "org.bluez.Network1",
                    "Disconnect",
                    ().to_variant(),
                )
                .await?;
            }
            _ if uuid == ALL_PROFILES => {
                call(
                    &self.system,
                    "org.bluez",
                    path,
                    DEVICE,
                    "Disconnect",
                    ().to_variant(),
                )
                .await?;
            }
            _ if short_uuid(uuid).is_some() => {
                call(
                    &self.system,
                    "org.bluez",
                    path,
                    DEVICE,
                    "DisconnectProfile",
                    (uuid,).to_variant(),
                )
                .await?;
            }
            _ => return Err("unsupported service UUID".into()),
        }
        Ok(())
    }

    fn remember_connection(
        self: &Rc<Self>,
        path: &str,
        device: &Properties,
        uuid: &str,
    ) -> Result<()> {
        if !self.enabled("RecentConns") {
            return Ok(());
        }
        let adapter_path = device
            .get("Adapter")
            .and_then(|value| value.get::<glib::variant::ObjectPath>())
            .ok_or("device has no adapter")?;
        let adapter = self
            .properties(adapter_path.as_str(), ADAPTER)
            .ok_or("device adapter is unavailable")?;
        let mut recent = self
            .config("recent")
            .value("recent-connections", Vec::<HashMap<String, String>>::new());
        let address: String = get(device, "Address");
        let adapter_address: String = get(&adapter, "Address");
        recent.retain(|item| {
            item.get("address") != Some(&address)
                || item.get("adapter") != Some(&adapter_address)
                || item.get("uuid").map(String::as_str) != Some(uuid)
        });
        recent.push(HashMap::from([
            ("adapter".into(), adapter_address),
            ("address".into(), address),
            ("alias".into(), get(device, "Alias")),
            ("icon".into(), get(device, "Icon")),
            ("name".into(), service_name(uuid).into()),
            ("uuid".into(), uuid.into()),
            (
                "time".into(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_secs_f64()
                    .to_string(),
            ),
            ("device".into(), path.into()),
        ]));
        self.config("recent")
            .set("recent-connections", &recent.to_variant())?;
        self.refresh();
        Ok(())
    }

    async fn nm_profiles(&self) -> Result<Vec<(glib::variant::ObjectPath, ConnectionSettings)>> {
        let reply = call(
            &self.system,
            NM,
            NM_SETTINGS,
            "org.freedesktop.NetworkManager.Settings",
            "ListConnections",
            ().to_variant(),
        )
        .await?;
        let paths: Vec<glib::variant::ObjectPath> = reply
            .child_value(0)
            .get()
            .ok_or("invalid NetworkManager connection list")?;
        let mut profiles = vec![];
        for path in paths {
            let reply = call(
                &self.system,
                NM,
                path.as_str(),
                "org.freedesktop.NetworkManager.Settings.Connection",
                "GetSettings",
                ().to_variant(),
            )
            .await?;
            let settings = reply
                .child_value(0)
                .get::<ConnectionSettings>()
                .ok_or("invalid NetworkManager profile")?;
            profiles.push((path, settings));
        }
        Ok(profiles)
    }

    async fn nm_device(&self, address: &str) -> Result<glib::variant::ObjectPath> {
        let reply = call(
            &self.system,
            NM,
            NM_PATH,
            NM,
            "GetDeviceByIpIface",
            (address,).to_variant(),
        )
        .await?;
        reply
            .child_value(0)
            .get()
            .ok_or_else(|| "NetworkManager Bluetooth device was not found".into())
    }

    async fn nm_connect(&self, device: &Properties, dun: bool) -> Result<()> {
        let address: String = get(device, "Address");
        let device_path = self.nm_device(&address).await?;
        let kind = if dun { "dun" } else { "panu" };
        let gsm_schema = gio::SettingsSchemaSource::default()
            .and_then(|source| source.lookup("org.blueman.gsmsetting", true))
            .ok_or("GSM settings schema is missing")?;
        let config = gio::Settings::new_full(
            &gsm_schema,
            None::<&gio::SettingsBackend>,
            Some(&format!("/org/blueman/gsmsettings/{address}/")),
        );
        let apn = config.string("apn").to_string();
        if dun && apn.is_empty() {
            return Err("No APN configured; configure dial-up settings in blueman-services".into());
        }
        let profile = self.nm_profiles().await?.into_iter().find(|(_, settings)| {
            settings.get("bluetooth").is_some_and(|bluetooth| {
                let bdaddr = bluetooth
                    .get("bdaddr")
                    .and_then(|value| value.get::<Vec<u8>>())
                    .map(|bytes| {
                        bytes
                            .iter()
                            .map(|byte| format!("{byte:02X}"))
                            .collect::<Vec<_>>()
                            .join(":")
                    });
                bdaddr.as_deref() == Some(address.as_str())
                    && get::<String>(bluetooth, "type") == kind
            })
        });
        let profile_path = if let Some((path, mut settings)) = profile {
            if dun {
                let gsm = settings.entry("gsm".into()).or_default();
                gsm.insert("apn".into(), apn.to_variant());
                gsm.insert("number".into(), config.string("number").to_variant());
                call(
                    &self.system,
                    NM,
                    path.as_str(),
                    "org.freedesktop.NetworkManager.Settings.Connection",
                    "Update",
                    (settings,).to_variant(),
                )
                .await?;
            }
            path
        } else {
            let uuid = glib::uuid_string_random();
            let bdaddr = address
                .split(':')
                .map(|pair| u8::from_str_radix(pair, 16))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut settings: ConnectionSettings = HashMap::from([
                (
                    "connection".into(),
                    HashMap::from([
                        ("type".into(), "bluetooth".to_variant()),
                        (
                            "id".into(),
                            format!("{} {kind}", get::<String>(device, "Alias")).to_variant(),
                        ),
                        ("uuid".into(), uuid.to_variant()),
                        ("autoconnect".into(), false.to_variant()),
                    ]),
                ),
                (
                    "bluetooth".into(),
                    HashMap::from([
                        ("type".into(), kind.to_variant()),
                        ("bdaddr".into(), bdaddr.to_variant()),
                    ]),
                ),
            ]);
            if dun {
                settings.insert(
                    "gsm".into(),
                    HashMap::from([
                        ("apn".into(), apn.to_variant()),
                        ("number".into(), config.string("number").to_variant()),
                    ]),
                );
            }
            let reply = call(
                &self.system,
                NM,
                NM_SETTINGS,
                "org.freedesktop.NetworkManager.Settings",
                "AddConnection",
                (settings,).to_variant(),
            )
            .await?;
            config.set_string(if dun { "nmdunuuid" } else { "nmpanuuid" }, &uuid)?;
            reply
                .child_value(0)
                .get::<glib::variant::ObjectPath>()
                .ok_or("invalid NetworkManager profile path")?
        };
        let reply = call(
            &self.system,
            NM,
            NM_PATH,
            NM,
            "ActivateConnection",
            (profile_path, device_path, object_path("/")?).to_variant(),
        )
        .await?;
        let active: glib::variant::ObjectPath = reply
            .child_value(0)
            .get()
            .ok_or("invalid NetworkManager active connection")?;
        self.wait_nm_active(active.as_str()).await
    }

    async fn wait_nm_active(&self, path: &str) -> Result<()> {
        // A property subscription avoids polling while NetworkManager negotiates the link.
        let (sender, receiver) =
            futures_channel::oneshot::channel::<std::result::Result<(), String>>();
        let sender = std::sync::Arc::new(std::sync::Mutex::new(Some(sender)));
        let callback = sender.clone();
        let subscription = self.system.signal_subscribe(
            Some(NM),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            Some(path),
            Some("org.freedesktop.NetworkManager.Connection.Active"),
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, args| {
                if let Some((_, props, _)) = args.get::<(String, Properties, Vec<String>)>() {
                    if let Some(state) = props.get("State").and_then(|value| value.get::<u32>()) {
                        if state == 2 || state == 4 {
                            if let Some(sender) = callback.lock().unwrap().take() {
                                let _ = sender.send(if state == 2 {
                                    Ok(())
                                } else {
                                    Err("NetworkManager connection failed".into())
                                });
                            }
                        }
                    }
                }
            },
        );
        let result = async {
            let reply = call(
                &self.system,
                NM,
                path,
                "org.freedesktop.DBus.Properties",
                "Get",
                ("org.freedesktop.NetworkManager.Connection.Active", "State").to_variant(),
            )
            .await?;
            let state = reply
                .child_value(0)
                .as_variant()
                .and_then(|value| value.get::<u32>())
                .ok_or("invalid NetworkManager state")?;
            if state == 2 {
                return Ok(());
            }
            if state == 4 {
                return Err("NetworkManager connection failed".into());
            }
            let timeout_sender = sender.clone();
            let timeout = glib::timeout_add_seconds_local_once(90, move || {
                if let Some(sender) = timeout_sender.lock().unwrap().take() {
                    let _ = sender.send(Err("NetworkManager connection timed out".into()));
                }
            });
            let result = receiver
                .await
                .map_err(|_| "NetworkManager state subscription closed")?;
            // The timeout owns its SourceId until it fires; avoid removing an expired source.
            if result
                .as_ref()
                .err()
                .is_none_or(|error| error != "NetworkManager connection timed out")
            {
                timeout.remove();
            }
            result.map_err(Into::into)
        }
        .await;
        self.system.signal_unsubscribe(subscription);
        result
    }

    async fn nm_disconnect(&self, device: &Properties) -> Result<()> {
        let path = self.nm_device(&get::<String>(device, "Address")).await?;
        let reply = call(
            &self.system,
            NM,
            path.as_str(),
            "org.freedesktop.DBus.Properties",
            "Get",
            ("org.freedesktop.NetworkManager.Device", "ActiveConnection").to_variant(),
        )
        .await?;
        let active = reply
            .child_value(0)
            .as_variant()
            .and_then(|value| value.get::<glib::variant::ObjectPath>())
            .ok_or("invalid NetworkManager active connection")?;
        if active.as_str() != "/" {
            call(
                &self.system,
                NM,
                NM_PATH,
                NM,
                "DeactivateConnection",
                (active,).to_variant(),
            )
            .await?;
        }
        Ok(())
    }

    pub fn update_network(self: &Rc<Self>) {
        let on = self.enabled("Networking") && self.config("network").value("nap-enable", false);
        if self.bluez_owner.borrow().is_empty() {
            self.nap_registered.borrow_mut().clear();
            return;
        }
        for (path, _) in self.adapters() {
            let registered = self.nap_registered.borrow().contains(&path);
            if on == registered {
                continue;
            }
            if on {
                self.nap_registered.borrow_mut().insert(path.clone());
            } else {
                self.nap_registered.borrow_mut().remove(&path);
            }
            let app = self.clone();
            spawn(async move {
                let result: Result<()> = async {
                    if on {
                        app.apply_bridge_settings().await?;
                    }
                    if on {
                        call(
                            &app.system,
                            "org.bluez",
                            &path,
                            "org.bluez.NetworkServer1",
                            "Register",
                            ("nap", "pan1").to_variant(),
                        )
                        .await?;
                    } else {
                        call(
                            &app.system,
                            "org.bluez",
                            &path,
                            "org.bluez.NetworkServer1",
                            "Unregister",
                            ("nap",).to_variant(),
                        )
                        .await?;
                    }
                    Ok(())
                }
                .await;
                if let Err(error) = result {
                    if on {
                        app.nap_registered.borrow_mut().remove(&path);
                    }
                    app.report(error);
                }
                Ok(())
            });
        }
    }

    pub async fn apply_bridge_settings(&self) -> Result<()> {
        if !self.enabled("Networking") || !self.config("network").value("nap-enable", false) {
            return Ok(());
        }
        let modern = self
            .config("network")
            .inner
            .as_ref()
            .and_then(|settings| settings.settings_schema())
            .is_some_and(|schema| schema.has_key("ip4-address"));
        if modern {
            if let Some(address) = self.config("network").value("ip4-address", None::<String>) {
                let netmask = self
                    .config("network")
                    .value("ip4-netmask", "255.255.255.0".to_string());
                let handler = self
                    .config("network")
                    .value("dhcp-handler", None::<String>)
                    .ok_or("no DHCP handler configured")?;
                call(
                    &self.system,
                    "org.blueman.Mechanism",
                    "/org/blueman/mechanism",
                    "org.blueman.Mechanism",
                    "EnableNetwork",
                    (address, netmask, handler, false).to_variant(),
                )
                .await?;
            }
        } else {
            call(
                &self.system,
                "org.blueman.Mechanism",
                "/org/blueman/mechanism",
                "org.blueman.Mechanism",
                "ReloadNetwork",
                ().to_variant(),
            )
            .await?;
        }
        Ok(())
    }

    pub fn watch_dns(&self) {
        self.system.signal_subscribe(
            Some("org.freedesktop.resolve1"),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            Some("/org/freedesktop/resolve1"),
            Some("org.freedesktop.resolve1.Manager"),
            gio::DBusSignalFlags::NONE,
            |_, _, _, _, _, args| {
                if args
                    .get::<(String, Properties, Vec<String>)>()
                    .is_some_and(|(_, changed, _)| changed.contains_key("DNS"))
                {
                    with_app(|app| spawn(async move { app.apply_bridge_settings().await }));
                }
            },
        );
        match gio::File::for_path("/etc/resolv.conf")
            .monitor_file(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>)
        {
            Ok(monitor) => {
                monitor.connect_changed(|_, _, _, _| {
                    with_app(|app| spawn(async move { app.apply_bridge_settings().await }))
                });
                *self.dns_monitor.borrow_mut() = Some(monitor);
            }
            Err(error) => crate::logging::write(6, error),
        }
    }
}

fn service_name(uuid: &str) -> &str {
    match short_uuid(uuid) {
        Some(0x1101) => "Serial Port",
        Some(0x1103) => "Dial-up Networking",
        Some(0x1115..=0x1117) => "Personal Area Networking",
        _ => "Audio and input profiles",
    }
}
