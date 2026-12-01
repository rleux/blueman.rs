use super::*;
use std::{
    io::Read,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
};

impl App {
    pub fn read_enabled(&self) {
        let overrides = self
            .config("general")
            .value("plugin-list", Vec::<String>::new());
        let enabled = PLUGINS
            .iter()
            .filter(|name| !overrides.iter().any(|entry| entry == &format!("!{name}")))
            .map(|name| name.to_string())
            .collect();
        *self.enabled.borrow_mut() = enabled;
    }

    pub fn watch_settings(self: &Rc<Self>) {
        for (name, settings) in self.settings.iter().filter_map(|(name, settings)| {
            settings.inner.as_ref().map(|settings| (*name, settings))
        }) {
            settings.connect_changed(None, move |_, key| {
                with_app(|app| {
                    if key == "plugin-list" {
                        app.read_enabled();
                    }
                    app.refresh();
                    app.update_autoconnect();
                    app.update_network();
                    if name == "network" && key != "nap-enable" {
                        spawn(async move { app.apply_bridge_settings().await });
                    }
                })
            });
        }
    }

    pub async fn configure_plugin(self: &Rc<Self>, name: &str, enabled: bool) -> Result<()> {
        if !PLUGINS.contains(&name) {
            return Err("plugin is not implemented in this Rust applet".into());
        }
        if ["Menu", "DBusService", "StandardItems"].contains(&name) && !enabled {
            return Err("this core plugin cannot be disabled".into());
        }
        let mut overrides = self
            .config("general")
            .value("plugin-list", Vec::<String>::new());
        overrides.retain(|entry| entry != name && entry != &format!("!{name}"));
        overrides.push(if enabled {
            name.into()
        } else {
            format!("!{name}")
        });
        self.config("general")
            .set("plugin-list", &overrides.to_variant())?;
        self.read_enabled();
        if name == "AuthAgent" && !self.bluez_owner.borrow().is_empty() {
            if enabled {
                self.register_agent().await?;
            } else {
                self.unregister_agent().await?;
            }
        }
        if name == "TransferService" {
            self.configure_transfer_agent().await?;
        }
        self.refresh();
        self.update_autoconnect();
        self.update_wakelock();
        self.update_network();
        self.emit("", "PluginsChanged", &().to_variant());
        Ok(())
    }

    pub fn show_plugins(self: &Rc<Self>) {
        if let Some(window) = self.plugin_window.borrow().as_ref() {
            window.present();
            return;
        }
        let window = gtk::Window::builder()
            .title("Blueman plugins (Rust)")
            .default_width(380)
            .default_height(540)
            .build();
        let scroller = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 6);
        rows.set_border_width(12);
        for name in PLUGINS {
            let checkbox = gtk::CheckButton::with_label(name);
            checkbox.set_active(self.enabled(name));
            checkbox.set_sensitive(!["Menu", "DBusService", "StandardItems"].contains(name));
            checkbox.connect_toggled(move |checkbox| {
                let enabled = checkbox.is_active();
                with_app(|app| {
                    spawn(async move {
                        if let Err(error) = app.configure_plugin(name, enabled).await {
                            app.report(error);
                        }
                        Ok(())
                    })
                });
            });
            rows.pack_start(&checkbox, false, false, 0);
        }
        scroller.add(&rows);
        window.add(&scroller);
        window.connect_delete_event(|_, _| {
            with_app(|app| {
                app.plugin_window.borrow_mut().take();
            });
            glib::Propagation::Proceed
        });
        window.show_all();
        *self.plugin_window.borrow_mut() = Some(window);
    }

    pub(super) fn update_tray(&self, next: &View, previous: &View) {
        let mut tray = self.tray.borrow_mut();
        if !self.enabled("StatusIcon") {
            tray.take();
            return;
        }
        let sni_enabled = self.enabled("StatusNotifierItem");
        if tray
            .as_ref()
            .is_some_and(|tray| tray.sni_enabled != sni_enabled)
        {
            tray.take();
        }
        if let Some(tray) = tray.as_ref() {
            if let Err(error) = tray.update(next, previous) {
                crate::logging::write(3, error);
            }
        } else {
            match crate::tray::Tray::new(next, sni_enabled) {
                Ok(created) => *tray = Some(created),
                Err(error) => crate::logging::write(3, error),
            }
        }
    }

    pub fn watch_tray(&self) {
        // A panel restart replaces only the tray objects, preserving device sessions.
        gio::bus_watch_name_on_connection(
            &self.session,
            crate::sni::WATCHER,
            gio::BusNameWatcherFlags::NONE,
            |_, _, _| {
                with_app(|app| {
                    app.tray.borrow_mut().take();
                    app.refresh();
                })
            },
            |_, _| {
                with_app(|app| {
                    app.tray.borrow_mut().take();
                    app.refresh();
                })
            },
        );
    }

    pub async fn set_power(self: &Rc<Self>, powered: bool) -> Result<()> {
        if self.pending_power.replace(true) {
            return Err("a power change is already in progress".into());
        }
        self.refresh();
        let result = async {
            if powered && self.hard_blocked() {
                return Err("Bluetooth is blocked by a hardware switch".into());
            }
            if self.enabled("KillSwitch") && !self.rfkill.borrow().is_empty() {
                let connman = call(
                    &self.system,
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "NameHasOwner",
                    ("net.connman",).to_variant(),
                )
                .await?;
                if connman.child_value(0).get::<bool>() == Some(true) {
                    call(
                        &self.system,
                        "net.connman",
                        "/net/connman/technology/bluetooth",
                        "net.connman.Technology",
                        "SetProperty",
                        ("Powered", powered.to_variant()).to_variant(),
                    )
                    .await?;
                } else {
                    call(
                        &self.system,
                        "org.blueman.Mechanism",
                        "/org/blueman/mechanism",
                        "org.blueman.Mechanism",
                        "SetRfkillState",
                        (powered,).to_variant(),
                    )
                    .await?;
                }
            }
            let mut errors = vec![];
            for (path, _) in self.adapters() {
                if let Err(error) = self
                    .set_property(&path, ADAPTER, "Powered", powered.to_variant())
                    .await
                {
                    errors.push(error.to_string());
                }
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("; ").into())
            }
        }
        .await;
        self.pending_power.set(false);
        self.refresh();
        result
    }

    pub fn watch_rfkill(self: &Rc<Self>) {
        if !self.enabled("KillSwitch") {
            return;
        }
        let file = gio::File::for_path("/dev/rfkill");
        match file.monitor_file(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>) {
            Ok(monitor) => {
                monitor.connect_changed(|_, _, _, _| with_app(|app| app.open_rfkill()));
                *self.rfkill_monitor.borrow_mut() = Some(monitor);
            }
            Err(error) => crate::logging::write(6, error),
        }
        self.open_rfkill();
    }

    fn open_rfkill(self: &Rc<Self>) {
        if let Some(source) = self.timers.borrow_mut().remove("rfkill") {
            source.remove();
        }
        self.rfkill.borrow_mut().clear();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/rfkill");
        let Ok(mut file) = file else {
            self.refresh();
            return;
        };
        let fd = file.as_raw_fd();
        let mut pending = vec![];
        let source = glib::source::unix_fd_add_local(
            fd,
            glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
            move |_, condition| {
                let mut keep =
                    !condition.intersects(glib::IOCondition::HUP | glib::IOCondition::ERR);
                let mut bytes = [0_u8; 256];
                if keep {
                    match file.read(&mut bytes) {
                        Ok(0) => keep = false,
                        Ok(size) => pending.extend_from_slice(&bytes[..size]),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(error) => {
                            crate::logging::write(3, error);
                            keep = false;
                        }
                    }
                }
                with_app(|app| {
                    while pending.len() >= 8 {
                        let event: Vec<_> = pending.drain(..8).collect();
                        if event[4] != 2 {
                            continue;
                        }
                        let id = u32::from_ne_bytes(event[..4].try_into().unwrap());
                        match event[5] {
                            0 | 2 => {
                                app.rfkill
                                    .borrow_mut()
                                    .insert(id, (event[6] != 0, event[7] != 0));
                            }
                            1 => {
                                app.rfkill.borrow_mut().remove(&id);
                            }
                            _ => {}
                        }
                    }
                    if !keep {
                        app.timers.borrow_mut().remove("rfkill");
                        app.rfkill.borrow_mut().clear();
                    }
                    app.refresh();
                });
                if keep {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            },
        );
        self.timers.borrow_mut().insert("rfkill", source);
    }

    pub fn update_autoconnect(self: &Rc<Self>) {
        if let Some(source) = self.timers.borrow_mut().remove("autoconnect") {
            source.remove();
        }
        if !self.enabled("AutoConnect") || !self.powered() || self.bluez_owner.borrow().is_empty() {
            return;
        }
        let services = self
            .config("autoconnect")
            .value("services", Vec::<(String, String)>::new());
        if services.is_empty() {
            return;
        }
        let interval = self
            .config("autoconnect")
            .value("interval", 60_i32)
            .clamp(30, 1800) as u32;
        let source = glib::timeout_add_seconds_local(interval, || {
            with_app(|app| {
                let services = app
                    .config("autoconnect")
                    .value("services", Vec::<(String, String)>::new());
                for (address, uuid) in services {
                    let Some((path, props)) = app.find_device(&address) else {
                        continue;
                    };
                    if get::<bool>(&props, "Connected") {
                        continue;
                    }
                    let app = app.clone();
                    spawn(async move {
                        if app.connect_service(&path, &uuid).await.is_ok()
                            && app.config("autoconnect").value("notification", true)
                        {
                            app.notify(
                                &get::<String>(&props, "Alias"),
                                "Automatically connected",
                                "bluetooth-symbolic",
                            );
                        }
                        Ok(())
                    });
                }
            });
            glib::ControlFlow::Continue
        });
        self.timers.borrow_mut().insert("autoconnect", source);
    }

    pub fn device_changed(
        self: &Rc<Self>,
        path: &str,
        interface: &str,
        old: &Properties,
        changed: &Properties,
    ) {
        if interface == DEVICE {
            if let Some(connected) = changed
                .get("Connected")
                .and_then(|value| value.get::<bool>())
            {
                if connected != get::<bool>(old, "Connected") {
                    if self.enabled("ConnectionNotifier") {
                        let props = self.properties(path, DEVICE).unwrap_or_default();
                        self.notify(
                            &get::<String>(&props, "Alias"),
                            if connected {
                                "Connected"
                            } else {
                                "Disconnected"
                            },
                            &get::<String>(&props, "Icon"),
                        );
                    }
                    if !connected {
                        self.serial_disconnected(path);
                    }
                    self.update_wakelock();
                }
                if !connected {
                    self.cancel_pairing_for(path, true);
                }
            }
            if changed.get("Paired").and_then(|value| value.get::<bool>()) == Some(true) {
                self.cancel_pairing_for(path, false);
            }
        }
    }

    pub fn notify(&self, title: &str, body: &str, icon: &str) {
        let bus = self.session.clone();
        let title = title.to_string();
        let body = body.to_string();
        let icon = icon.to_string();
        spawn(async move {
            let parameters = (
                "Blueman",
                0_u32,
                icon,
                title,
                body,
                Vec::<String>::new(),
                HashMap::from([("transient", true.to_variant())]),
                -1_i32,
            )
                .to_variant();
            call(
                &bus,
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "Notify",
                parameters,
            )
            .await?;
            Ok(())
        });
    }

    pub fn update_wakelock(self: &Rc<Self>) {
        let gaming = self.enabled("GameControllerWakelock")
            && self.devices().iter().any(|(_, props)| {
                get::<bool>(props, "Connected")
                    && matches!(get::<u32>(props, "Class") & 0x1fff, 0x504 | 0x508)
            });
        let cookie = self.inhibition.get();
        if gaming && cookie == 0 {
            self.inhibition.set(u32::MAX);
            let app = self.clone();
            spawn(async move {
                let reply = call(
                    &app.session,
                    "org.freedesktop.ScreenSaver",
                    "/org/freedesktop/ScreenSaver",
                    "org.freedesktop.ScreenSaver",
                    "Inhibit",
                    ("Blueman", "Bluetooth game controller connected").to_variant(),
                )
                .await;
                match reply {
                    Ok(reply) => {
                        app.inhibition.set(
                            reply
                                .child_value(0)
                                .get::<u32>()
                                .ok_or("invalid screensaver cookie")?,
                        );
                        app.update_wakelock();
                    }
                    Err(error) => {
                        app.inhibition.set(0);
                        return Err(error);
                    }
                }
                Ok(())
            });
        } else if !gaming && cookie != 0 && cookie != u32::MAX {
            self.inhibition.set(0);
            let session = self.session.clone();
            spawn(async move {
                call(
                    &session,
                    "org.freedesktop.ScreenSaver",
                    "/org/freedesktop/ScreenSaver",
                    "org.freedesktop.ScreenSaver",
                    "UnInhibit",
                    (cookie,).to_variant(),
                )
                .await?;
                Ok(())
            });
        }
    }

    pub fn shutdown(&self) {
        self.tray.borrow_mut().take();
        self.cancel_pairing();
        self.cancel_incoming_request();
        self.serial.stop();
        for (_, source) in self.timers.borrow_mut().drain() {
            source.remove();
        }
        let cookie = self.inhibition.get();
        if cookie != 0 && cookie != u32::MAX {
            let _ = self.session.call_sync(
                Some("org.freedesktop.ScreenSaver"),
                "/org/freedesktop/ScreenSaver",
                "org.freedesktop.ScreenSaver",
                "UnInhibit",
                Some(&(cookie,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1000,
                None::<&gio::Cancellable>,
            );
        }
    }
}
