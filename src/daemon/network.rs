pub(super) mod sharing;

use super::*;

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_SETTINGS: &str = "/org/freedesktop/NetworkManager/Settings";
type ConnectionSettings = HashMap<String, Properties>;

impl App {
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

    pub(super) async fn nm_connect(&self, device: &Properties, dun: bool) -> Result<()> {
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
        self.wait_nm_active_on(NM, path).await
    }

    async fn wait_nm_active_on(&self, owner: &str, path: &str) -> Result<()> {
        // A property subscription avoids polling while NetworkManager negotiates the link.
        let (sender, receiver) =
            futures_channel::oneshot::channel::<std::result::Result<(), String>>();
        let sender = std::sync::Arc::new(std::sync::Mutex::new(Some(sender)));
        let callback = sender.clone();
        let latest = std::sync::Arc::new(std::sync::Mutex::new(None));
        let changed_state = latest.clone();
        let subscription = self.system.signal_subscribe(
            Some(owner),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            Some(path),
            Some("org.freedesktop.NetworkManager.Connection.Active"),
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, args| {
                if let Some((_, props, _)) = args.get::<(String, Properties, Vec<String>)>() {
                    if let Some(state) = props.get("State").and_then(|value| value.get::<u32>()) {
                        *changed_state.lock().unwrap() = Some(state);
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
        let _subscription = Subscription {
            bus: &self.system,
            id: Some(subscription),
        };
        async {
            let reply = call(
                &self.system,
                owner,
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
            // A notification received during Get is newer than its property snapshot.
            let state = latest.lock().unwrap().unwrap_or(state);
            if state == 2 {
                return Ok(());
            }
            if state == 4 {
                return Err("NetworkManager connection failed".into());
            }
            futures_lite::future::race(
                async {
                    receiver
                        .await
                        .map_err(|_| "NetworkManager state subscription closed")?
                        .map_err(Into::into)
                },
                async {
                    glib::timeout_future_seconds(90).await;
                    Err("NetworkManager connection timed out".into())
                },
            )
            .await
        }
        .await
    }

    pub(super) async fn nm_disconnect(&self, device: &Properties) -> Result<()> {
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
}

struct Subscription<'a> {
    bus: &'a gio::DBusConnection,
    id: Option<gio::SignalSubscriptionId>,
}
impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.bus.signal_unsubscribe(id);
        }
    }
}
