use super::*;

thread_local! {
    static STANDARD_START: Rc<Row> = Rc::new(Row::separator(21 << 8));
    static STANDARD_END: Rc<Row> = Rc::new(Row::separator(51 << 8));
    static EXIT: Rc<Row> = Rc::new(Row::new(
        100 << 8, "_Exit", "application-exit-symbolic", Action::Quit,
    ));
    static STANDARD_ROWS: [[Rc<Row>; 5]; 2] = [false, true].map(|powered| {
        [
            (60, "_Devices…", "bluetooth-symbolic", Action::Manager),
            (70, "Adap_ters…", "bluetooth-symbolic", Action::Launch("blueman-adapters".into())),
            (80, "_Local Services…", "document-properties-symbolic", Action::Launch("blueman-services".into())),
            (85, "_Plugins", "application-x-addon-symbolic", Action::Plugins),
            (90, "_About", "help-about-symbolic", Action::About),
        ].map(|(priority, label, icon, action)| {
            let mut row = Row::new(priority << 8, label, icon, action);
            row.sensitive = powered || !matches!(priority, 60 | 70);
            Rc::new(row)
        })
    });
}

const STATUS_API: &str = r#"
<method name="GetIconName"><arg type="s" direction="out"/></method>
<method name="GetToolTipTitle"><arg type="s" direction="out"/></method>
<method name="GetToolTipText"><arg type="s" direction="out"/></method>
<method name="GetVisibility"><arg type="b" direction="out"/></method>
<method name="GetStatusIconImplementations"><arg type="as" direction="out"/></method>
<method name="Activate"/>
<signal name="IconNameChanged"><arg type="s"/></signal>
<signal name="ToolTipTitleChanged"><arg type="s"/></signal>
<signal name="ToolTipTextChanged"><arg type="s"/></signal>
<signal name="VisibilityChanged"><arg type="b"/></signal>"#;
const MENU_API: &str = r#"
<method name="GetMenu"><arg type="aa{sv}" direction="out"/></method>
<method name="ActivateMenuItem"><arg type="ai" direction="in"/></method>
<signal name="MenuChanged"><arg type="aa{sv}"/></signal>"#;
const POWER_API: &str = r#"
<method name="GetBluetoothStatus"><arg type="b" direction="out"/></method>
<method name="SetBluetoothStatus"><arg type="b" direction="in"/></method>
<signal name="BluetoothStatusChanged"><arg type="b"/></signal>"#;
const PLUGIN_API: &str = r#"
<method name="QueryPlugins"><arg type="as" direction="out"/></method>
<method name="QueryAvailablePlugins"><arg type="as" direction="out"/></method>
<method name="SetPluginConfig"><arg type="s" direction="in"/><arg type="b" direction="in"/></method>
<method name="ConnectService"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
<method name="DisconnectService"><arg type="o" direction="in"/><arg type="s" direction="in"/><arg type="d" direction="in"/></method>
<method name="OpenPluginDialog"/>
<signal name="PluginsChanged"/>"#;

impl App {
    pub fn register_dbus(&self) -> Result<()> {
        let xml = format!(
            r#"<node>
            <interface name="{NAME}">{STATUS_API}{MENU_API}{POWER_API}{PLUGIN_API}</interface>
            <interface name="{NAME}.StatusIcon">{STATUS_API}</interface>
            <interface name="{NAME}.Menu">{MENU_API}</interface>
            <interface name="{NAME}.PowerManager">{POWER_API}</interface>
            </node>"#
        );
        let node = gio::DBusNodeInfo::for_xml(&xml)?;
        for interface in node.interfaces() {
            self.session.register_object(
                PATH,
                interface,
                |_, _, _, _, method, args, invocation| {
                    let method = method.to_string();
                    with_app(|app| {
                        glib::MainContext::default().spawn_local(async move {
                            match app.handle_method(&method, args).await {
                                Ok(reply) => invocation.return_value(Some(&reply)),
                                Err(error) => invocation.return_dbus_error(
                                    "org.blueman.Error.Failed",
                                    &error.to_string(),
                                ),
                            }
                        });
                    });
                },
                |_, _, _, _, _| ().to_variant(),
                |_, _, _, _, _, _| false,
            )?;
        }
        Ok(())
    }

    async fn handle_method(
        self: &Rc<Self>,
        method: &str,
        args: glib::Variant,
    ) -> Result<glib::Variant> {
        match method {
            "GetIconName" => return Ok((&self.view.borrow().icon,).to_variant()),
            "GetToolTipTitle" => return Ok((&self.view.borrow().title,).to_variant()),
            "GetToolTipText" => return Ok((&self.view.borrow().text,).to_variant()),
            "GetVisibility" => return Ok((self.view.borrow().visible,).to_variant()),
            "GetBluetoothStatus" => return Ok((self.powered(),).to_variant()),
            "GetStatusIconImplementations" => {
                let mut implementations = vec![];
                if self.enabled("StatusNotifierItem") {
                    implementations.push("StatusNotifierItem");
                }
                implementations.push("GtkStatusIcon");
                return Ok((implementations,).to_variant());
            }
            "GetMenu" => {
                return Ok((self
                    .view
                    .borrow()
                    .menu
                    .iter()
                    .map(|row| row.wire(true))
                    .collect::<Vec<_>>(),)
                    .to_variant())
            }
            "QueryPlugins" => {
                return Ok((self.enabled.borrow().iter().cloned().collect::<Vec<_>>(),).to_variant())
            }
            "QueryAvailablePlugins" => return Ok((PLUGINS,).to_variant()),
            "SetBluetoothStatus" => {
                let (powered,) = args.get::<(bool,)>().ok_or("invalid power state")?;
                self.set_power(powered).await?;
            }
            "Activate" => self.activate(Action::Manager).await?,
            "OpenPluginDialog" => self.show_plugins(),
            "SetPluginConfig" => {
                let (name, enabled) = args
                    .get::<(String, bool)>()
                    .ok_or("invalid plugin configuration")?;
                self.configure_plugin(&name, enabled).await?;
            }
            "ActivateMenuItem" => {
                let (indexes,) = args.get::<(Vec<i32>,)>().ok_or("invalid menu indexes")?;
                let action = {
                    let view = self.view.borrow();
                    let id = *indexes.first().ok_or("empty menu path")?;
                    let row = view
                        .menu
                        .iter()
                        .find(|row| row.id == id)
                        .ok_or("unknown menu item")?;
                    if !row.sensitive {
                        return Err("menu item is disabled".into());
                    }
                    let row = match indexes.as_slice() {
                        [_] if row.children.is_empty() => row.as_ref(),
                        [_, child] => usize::try_from(*child)
                            .ok()
                            .and_then(|child| row.children.get(child))
                            .ok_or("invalid submenu index")?,
                        _ => return Err("invalid menu path".into()),
                    };
                    if !row.sensitive {
                        return Err("menu item is disabled".into());
                    }
                    row.action.clone()
                };
                self.activate(action).await?;
            }
            "ConnectService" => {
                let (path, uuid) = args
                    .get::<(glib::variant::ObjectPath, String)>()
                    .ok_or("invalid connection request")?;
                self.connect_service(path.as_str(), &uuid).await?;
            }
            "DisconnectService" => {
                let (path, uuid, port) = args
                    .get::<(glib::variant::ObjectPath, String, f64)>()
                    .ok_or("invalid disconnection request")?;
                if !port.is_finite()
                    || port.fract() != 0.0
                    || !(0.0..=i16::MAX as f64).contains(&port)
                {
                    return Err("invalid RFCOMM port".into());
                }
                self.disconnect_service(path.as_str(), &uuid, port as i16)
                    .await?;
            }
            _ => return Err("unknown applet method".into()),
        }
        Ok(().to_variant())
    }

    pub fn render(&self, menu: Option<Menu>) -> View {
        let powered = self.powered();
        let connected: Vec<_> = self
            .objects
            .borrow()
            .iter()
            .filter_map(|(path, interfaces)| {
                let props = interfaces.get(DEVICE)?;
                get::<bool>(props, "Connected").then(|| (path.clone(), props.clone()))
            })
            .collect();
        let active = self.enabled("ShowConnected") && !connected.is_empty();
        let mut icon = if active {
            "blueman-active"
        } else if self.enabled("PowerManager") && !powered {
            "blueman-disabled"
        } else {
            "blueman-tray"
        }
        .to_string();
        if self.config("general").value("symbolic-status-icons", false) {
            icon.push_str("-symbolic");
        }
        let title = if active {
            "Bluetooth Active"
        } else if powered {
            "Bluetooth Enabled"
        } else {
            "Bluetooth Disabled"
        }
        .into();
        let text = if active {
            connected
                .iter()
                .filter(|(path, props)| !self.is_extension_control(path, props))
                .map(|(path, props)| {
                    let mut name =
                        glib::markup_escape_text(&get::<String>(props, "Alias")).to_string();
                    let regular = self.properties(path, BATTERY).and_then(|battery| {
                        battery
                            .get("Percentage")
                            .and_then(|value| value.get::<u8>())
                    });
                    let battery =
                        self.extension_battery(path, &get::<String>(props, "Address"), regular);
                    if let Some(percent) = battery {
                        name.push_str(&format!(" 🔋{percent}%"));
                    }
                    if let Some(status) = self.extension_tooltip(&get::<String>(props, "Address")) {
                        name.push_str(&format!(" — {status}"));
                    }
                    name
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            String::new()
        };
        let visible = self.enabled("StatusIcon")
            && (!self.adapters().is_empty()
                || (self.enabled("KillSwitch")
                    && !self.hard_blocked()
                    && self.rfkill.borrow().values().any(|(soft, _)| *soft)));
        View {
            icon,
            title,
            text,
            visible,
            powered,
            menu: menu.unwrap_or_else(|| self.render_menu(powered, &connected)),
        }
    }

    fn render_menu(&self, powered: bool, connected: &[(String, Properties)]) -> Menu {
        let mut menu = vec![];
        if self.enabled("PowerManager") {
            let mut row = Row::new(
                256,
                if powered {
                    "<b>Turn Bluetooth _Off</b>"
                } else {
                    "<b>Turn Bluetooth _On</b>"
                },
                if powered {
                    "bluetooth-disabled-symbolic"
                } else {
                    "bluetooth-symbolic"
                },
                Action::Power,
            );
            row.markup = true;
            row.sensitive = !self.hard_blocked() && !self.pending_power.get();
            menu.push(Rc::new(row));
        }
        if self.enabled("DiscvManager") {
            if let Some((path, adapter)) = self.default_adapter() {
                if get::<bool>(&adapter, "Powered") {
                    let discoverable = get::<bool>(&adapter, "Discoverable");
                    let mut row = Row::new(
                        20 << 8,
                        if discoverable {
                            "Stop being _discoverable"
                        } else {
                            "_Make Discoverable"
                        },
                        "edit-find-symbolic",
                        Action::Discoverable,
                    );
                    row.sensitive = discoverable || self.ble_pairing_alias.borrow().is_none();
                    if let Some(name) = self.ble_pairing_name(&path) {
                        row.tooltip = Some(format!("Select {name} in the device's Bluetooth settings to pair over BLE. Confirm matching pairing codes on both devices."));
                    }
                    menu.push(Rc::new(row));
                }
            }
        }
        if self.enabled("Networking") {
            menu.push(Rc::new(self.network_sharing_row()));
        }
        if self.enabled("AirDrop") {
            menu.push(Rc::new(self.airdrop_row()));
        }
        if self.enabled("StandardItems") {
            menu.push(STANDARD_START.with(Rc::clone));
        }
        let airdrop_enabled = self.enabled("AirDrop") && self.enabled("StandardItems");
        let devices = || {
            connected
                .iter()
                .filter(|(path, props)| !self.is_extension_control(path, props))
                .take(256)
        };
        let mut device_extras = self.extension_rows();
        let mut device_ids = self.device_menu_ids.borrow_mut();
        device_ids.retain(|path, _| devices().any(|(current, _)| current == path));
        for (path, props) in devices() {
            let mut extras = Vec::new();
            device_extras.retain(|(device, row)| {
                if device == path {
                    extras.push(row.clone());
                    false
                } else {
                    true
                }
            });
            let air_send = airdrop_enabled && self.airdrop_peer_supported(path, props);
            let obex_send = self.enabled("StandardItems") && supports_object_push(props);
            let clipboard = self.clipboard_rows(path, props);
            let mouse = self.mouse_rows(path, props);
            let auto_connect = self.enabled("AutoConnect")
                && !is_iphone(props)
                && get::<bool>(props, "Paired")
                && !get::<Vec<String>>(props, "UUIDs")
                    .iter()
                    .any(|uuid| short_uuid(uuid) == Some(0x1812));
            let lock_session =
                is_iphone(props) && (self.enabled("ANCS") || self.proximity_lock.enabled(props));
            let disconnect = self.enabled("DisconnectItems");
            if !disconnect
                && !air_send
                && !obex_send
                && clipboard.is_empty()
                && mouse.is_empty()
                && !auto_connect
                && !lock_session
                && extras.is_empty()
            {
                continue;
            }
            let index = if let Some(index) = device_ids.get(path) {
                *index
            } else {
                let Some(index) =
                    (0..=u8::MAX).find(|index| !device_ids.values().any(|used| used == index))
                else {
                    continue;
                };
                device_ids.insert(path.clone(), index);
                index
            };
            let mut device = Row::new(
                (25 << 8) + i32::from(index),
                &get::<String>(props, "Alias"),
                &get::<String>(props, "Icon"),
                Action::None,
            );
            for extra in extras {
                device.tooltip = extra.tooltip;
                device.children.extend(extra.children);
            }
            if !device.children.is_empty()
                && (air_send
                    || obex_send
                    || !clipboard.is_empty()
                    || !mouse.is_empty()
                    || auto_connect
                    || disconnect)
            {
                device.children.push(Row::separator(0));
            }
            if air_send {
                device.children.push(self.airdrop_send_row(path));
            }
            if obex_send {
                let mut send = Row::new(
                    0,
                    "Send _Files…",
                    "blueman-send-symbolic",
                    Action::SendFiles(path.clone()),
                );
                send.sensitive = props
                    .get("Adapter")
                    .and_then(|value| value.get::<glib::variant::ObjectPath>())
                    .and_then(|adapter| self.properties(adapter.as_str(), ADAPTER))
                    .is_some_and(|adapter| get::<bool>(&adapter, "Powered"));
                device.children.push(send);
            }
            let has_sharing = !clipboard.is_empty() || !mouse.is_empty();
            for sharing in [clipboard, mouse] {
                if sharing.is_empty() {
                    continue;
                }
                if device.children.last().is_some_and(|row| row.text.is_some()) {
                    device.children.push(Row::separator(0));
                }
                device.children.extend(sharing);
            }
            if has_sharing && (auto_connect || lock_session || disconnect) {
                device.children.push(Row::separator(0));
            }
            if auto_connect {
                let enabled = self.connections.autoconnect_enabled(self, props);
                let mut auto = Row::new(
                    0,
                    "_Auto-connect",
                    "bluetooth-symbolic",
                    Action::AutoConnect(path.clone(), !enabled),
                );
                auto.toggle_type = Some("checkmark");
                auto.toggle_state = Some(enabled);
                auto.tooltip = Some("Automatically reconnect audio and input profiles when this device is available.".into());
                device.children.push(auto);
            }
            if lock_session {
                let checked = self.proximity_lock.enabled(props);
                let mut lock = Row::new(
                    0,
                    "Lock session on disconnect",
                    "system-lock-screen-symbolic",
                    Action::ProximityLock(path.clone(), !checked),
                );
                lock.toggle_type = Some("checkmark");
                lock.toggle_state = Some(checked);
                lock.sensitive = checked || self.proximity_lock_eligible(path, props);
                lock.tooltip = Some(if lock.sensitive {
                    "Lock when this iPhone drops its connection and unlock that lock when it reconnects."
                } else {
                    "Bond and trust this iPhone and enable the ANCS plugin first."
                }.into());
                device.children.push(lock);
            }
            if disconnect {
                device.children.push(Row::new(
                    0,
                    "Disconnect",
                    "bluetooth-disconnected-symbolic",
                    Action::Disconnect(path.clone()),
                ));
            }
            menu.push(Rc::new(device));
        }
        drop(device_ids);
        if self.enabled("RecentConns") {
            let mut recent = self
                .config("recent")
                .value("recent-connections", Vec::<HashMap<String, String>>::new());
            recent.sort_by(|a, b| {
                b.get("time")
                    .and_then(|time| time.parse::<f64>().ok())
                    .unwrap_or_default()
                    .total_cmp(
                        &a.get("time")
                            .and_then(|time| time.parse::<f64>().ok())
                            .unwrap_or_default(),
                    )
            });
            let mut row = Row::new(
                27 << 8,
                "Recent _Connections…",
                "document-open-recent-symbolic",
                Action::None,
            );
            for item in recent
                .into_iter()
                .filter_map(|item| {
                    let device = item.get("address").and_then(|address| {
                        item.get("adapter")
                            .and_then(|adapter| self.find_device_on_adapter(address, Some(adapter)))
                    });
                    if device.as_ref().is_some_and(|(path, props)| {
                        get::<bool>(props, "Connected") || self.is_extension_control(path, props)
                    }) {
                        None
                    } else {
                        Some((item, device))
                    }
                })
                .take(self.config("recent").value("max-items", 6_i32).clamp(1, 20) as usize)
            {
                let (item, device) = item;
                let uuid = item.get("uuid").cloned().unwrap_or_default();
                let alias = item.get("alias").cloned().unwrap_or_default();
                let name = item
                    .get("name")
                    .cloned()
                    .unwrap_or_else(|| "Audio and input profiles".into());
                let mut child = Row::new(
                    0,
                    &format!("{name} on {alias}"),
                    item.get("icon").map(String::as_str).unwrap_or("blueman"),
                    device
                        .as_ref()
                        .map(|(path, _)| Action::Connect(path.clone(), uuid))
                        .unwrap_or(Action::None),
                );
                child.sensitive = powered && device.is_some();
                row.children.push(child);
            }
            row.sensitive = powered && !row.children.is_empty();
            menu.push(Rc::new(row));
        }
        if self.enabled("StandardItems") {
            if menu.last().is_some_and(|row| row.text.is_some()) {
                menu.push(STANDARD_END.with(Rc::clone));
            }
            STANDARD_ROWS.with(|rows| menu.extend(rows[usize::from(powered)].iter().cloned()));
        }
        if self.enabled("ExitItem") {
            menu.push(EXIT.with(Rc::clone));
        }
        menu.sort_by_key(|row| row.id);
        menu.into()
    }

    fn default_adapter(&self) -> Option<(String, Properties)> {
        let adapters = self.adapters();
        let last = self.config("general").value("last-adapter", String::new());
        adapters
            .iter()
            .find(|(path, props)| *path == last || get::<String>(props, "Address") == last)
            .cloned()
            .or_else(|| adapters.into_iter().next())
    }

    pub(crate) async fn activate(self: &Rc<Self>, action: Action) -> Result<()> {
        match action {
            Action::AncsRetry(device) => self.retry_ancs(&device).await?,
            Action::Ams(device, command) => self.ams_command(&device, command).await?,
            Action::Extension(device, command) => self.extension_action(&device, command).await?,
            Action::None => return Err("menu item has no action".into()),
            Action::Power => self.set_power(!self.powered()).await?,
            Action::Discoverable => {
                let (path, adapter) = self.default_adapter().ok_or("no Bluetooth adapter")?;
                if get::<bool>(&adapter, "Discoverable") {
                    self.set_property(&path, ADAPTER, "Discoverable", false.to_variant())
                        .await?;
                    return Ok(());
                }
                let time = self
                    .config("discovery")
                    .value("time", 60_i32)
                    .clamp(60, 600) as u32;
                self.set_property(&path, ADAPTER, "DiscoverableTimeout", time.to_variant())
                    .await?;
                self.set_property(&path, ADAPTER, "Discoverable", true.to_variant())
                    .await?;
            }
            Action::Disconnect(path) => self.disconnect_service(&path, ALL_PROFILES, 0).await?,
            Action::Connect(path, uuid) => self.connect_service(&path, &uuid).await?,
            Action::Launch(program) => self.launch(&program, &[]),
            Action::SendAirDrop(peer) => self.choose_airdrop_files(&peer)?,
            Action::ShareClipboard(path) => {
                let app = self.clone();
                spawn(async move {
                    if let Err(error) = app.share_clipboard(&path, None).await {
                        app.notify(
                            "Clipboard sharing failed",
                            &glib::markup_escape_text(&error.to_string()),
                            "dialog-error",
                        );
                    }
                    Ok(())
                });
            }
            Action::AutoShareClipboard(path, enabled) => self.set_auto_clipboard(&path, enabled)?,
            Action::ShareMouse(path, side) => self.set_mouse_side(&path, side)?,
            Action::SendFiles(path) => {
                let props = self
                    .properties(&path, DEVICE)
                    .ok_or("device is unavailable")?;
                if !self.enabled("StandardItems") || !supports_object_push(&props) {
                    return Err("device does not support Object Push".into());
                }
                let destination =
                    address(&get::<String>(&props, "Address")).ok_or("invalid device address")?;
                let adapter = props
                    .get("Adapter")
                    .and_then(|value| value.get::<glib::variant::ObjectPath>())
                    .and_then(|path| self.properties(path.as_str(), ADAPTER))
                    .ok_or("device adapter is unavailable")?;
                if !get::<bool>(&adapter, "Powered") {
                    return Err("device adapter is powered off".into());
                }
                let source = address(&get::<String>(&adapter, "Address"))
                    .ok_or("invalid adapter address")?;
                self.launch(
                    "blueman-sendto",
                    &["--device", &destination, "--source", &source],
                );
            }
            Action::Manager => {
                let toggle = self
                    .config("standard")
                    .value("toggle-manager-onclick", false);
                let (interface, method, parameters) = if toggle {
                    let reply = call(
                        &self.session,
                        "org.freedesktop.DBus",
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus",
                        "NameHasOwner",
                        ("org.blueman.Manager",).to_variant(),
                    )
                    .await?;
                    if reply.child_value(0).get::<bool>() == Some(true) {
                        (
                            "org.freedesktop.Application",
                            "ActivateAction",
                            ("Quit", Vec::<glib::Variant>::new(), Properties::new()).to_variant(),
                        )
                    } else {
                        (
                            "org.freedesktop.Application",
                            "Activate",
                            (Properties::new(),).to_variant(),
                        )
                    }
                } else {
                    (
                        "org.freedesktop.Application",
                        "Activate",
                        (Properties::new(),).to_variant(),
                    )
                };
                call(
                    &self.session,
                    "org.blueman.Manager",
                    "/org/blueman/Manager",
                    interface,
                    method,
                    parameters,
                )
                .await?;
            }
            Action::AutoConnect(path, enabled) => {
                self.connections.set_autoconnect(self, &path, enabled)?
            }
            Action::ProximityLock(path, enabled) => self.set_proximity_lock(&path, enabled)?,
            Action::NetworkSharing(enabled) => self.set_network_sharing(enabled)?,
            Action::AirDrop(enabled) => self.set_airdrop(enabled)?,
            Action::Plugins => self.show_plugins(),
            Action::About => {
                let dialog = gtk::AboutDialog::builder()
                    .program_name("blueman.rs")
                    .version(env!("CARGO_PKG_VERSION"))
                    .license_type(gtk::License::Gpl30)
                    .website("https://github.com/blueman-project/blueman")
                    .build();
                dialog.connect_response(|dialog, _| dismiss(dialog));
                dialog.show();
            }
            Action::Quit => self.loop_.quit(),
        }
        Ok(())
    }
}
