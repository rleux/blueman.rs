mod agent;
mod airdrop;
mod autoconnect_advert;
mod ble_pairing;
mod bluetooth_link;
mod bluetooth_packet;
mod bluetooth_service;
mod bluez_cache;
mod classic_bluetooth;
mod clipboard;
mod connection;
mod dbus;
mod edifier;
mod edifier_protocol;
mod extensions;
mod logitech;
pub(crate) mod model;
mod mouse;
mod network;
mod plugins;
mod proximity_lock;
mod serial;
mod transfer;

use gtk::{gio, glib, prelude::*};
use model::*;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    rc::Rc,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const NAME: &str = "org.blueman.Applet";
pub const PATH: &str = "/org/blueman/Applet";
pub const PLUGINS: &[&str] = &[
    "Menu",
    "StatusIcon",
    "PowerManager",
    "KillSwitch",
    "ShowConnected",
    "AuthAgent",
    "StandardItems",
    "DBusService",
    "SerialManager",
    "DisconnectItems",
    "AutoConnect",
    "DiscvManager",
    "NMPANSupport",
    "StatusNotifierItem",
    "RecentConns",
    "Networking",
    "ExitItem",
    "GameControllerWakelock",
    "NMDUNSupport",
    "TransferService",
    "ConnectionNotifier",
    "Edifier",
    "Logitech",
    "AirPods",
    "AirDrop",
    "AMS",
    "ANCS",
];
thread_local! { static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) }; }

// GIO dispatches these callbacks on the main context where they were registered.
pub fn with_app(f: impl FnOnce(Rc<App>)) {
    let app = APP.with(|slot| slot.borrow().clone());
    if let Some(app) = app {
        f(app);
    }
}

pub fn spawn(future: impl Future<Output = Result<()>> + 'static) {
    glib::MainContext::default().spawn_local(async move {
        if let Err(error) = future.await {
            crate::logging::write(3, error);
        }
    });
}

pub async fn call(
    bus: &gio::DBusConnection,
    name: &str,
    path: &str,
    interface: &str,
    method: &str,
    parameters: glib::Variant,
) -> Result<glib::Variant> {
    Ok(bus
        .call_future(
            Some(name),
            path,
            interface,
            method,
            Some(&parameters),
            None,
            gio::DBusCallFlags::NONE,
            30_000,
        )
        .await?)
}

pub fn object_path(path: &str) -> Result<glib::variant::ObjectPath> {
    Ok(glib::variant::ObjectPath::try_from(path)?)
}

fn dismiss(dialog: &impl IsA<gtk::Widget>) {
    // Only our owned dialogs reach here, after pending invocations have been removed.
    unsafe {
        dialog.destroy();
    }
}

pub struct App {
    session: gio::DBusConnection,
    system: gio::DBusConnection,
    application: gio::Application,
    loop_: glib::MainLoop,
    objects: RefCell<Objects>,
    cache_ordering: RefCell<bluez_cache::Ordering>,
    bluez_owner: RefCell<String>,
    settings: BTreeMap<&'static str, Settings>,
    enabled: RefCell<BTreeSet<String>>,
    view: RefCell<View>,
    device_menu_ids: RefCell<BTreeMap<String, u8>>,
    pending_power: Cell<bool>,
    rfkill: RefCell<BTreeMap<u32, (bool, bool)>>,
    rfkill_monitor: RefCell<Option<gio::FileMonitor>>,
    timers: RefCell<HashMap<&'static str, glib::SourceId>>,
    connections: connection::Connections,
    proximity_lock: proximity_lock::ProximityLock,
    autoconnect_adverts: autoconnect_advert::Advertisements,
    ble_pairing: RefCell<Option<Rc<ble_pairing::Pairing>>>,
    ble_pairing_alias: RefCell<Option<Rc<ble_pairing::Alias>>>,
    ble_pairing_seen: RefCell<BTreeSet<(String, String)>>,
    agent: agent::Agent,
    transfer: transfer::Transfers,
    serial: serial::Serial,
    extensions: extensions::Extensions,
    sharing: network::sharing::Sharing,
    airdrop: airdrop::AirDrop,
    clipboard: clipboard::Sharing,
    mouse: mouse::Sharing,
    inhibition: Cell<u32>,
    plugin_window: RefCell<Option<gtk::Window>>,
    tray: RefCell<Option<crate::tray::Tray>>,
}

impl App {
    fn config(&self, name: &str) -> &Settings {
        &self.settings[name]
    }
    fn enabled(&self, name: &str) -> bool {
        self.enabled.borrow().contains(name)
    }

    fn properties(&self, path: &str, interface: &str) -> Option<Properties> {
        self.objects
            .borrow()
            .get(path)
            .and_then(|interfaces| interfaces.get(interface))
            .cloned()
    }

    fn devices(&self) -> Vec<(String, Properties)> {
        self.interface_objects(DEVICE)
    }
    fn adapters(&self) -> Vec<(String, Properties)> {
        self.interface_objects(ADAPTER)
    }
    fn interface_objects(&self, interface: &str) -> Vec<(String, Properties)> {
        self.objects
            .borrow()
            .iter()
            .filter_map(|(path, interfaces)| {
                interfaces
                    .get(interface)
                    .map(|props| (path.clone(), props.clone()))
            })
            .collect()
    }

    fn find_device(&self, address_: &str) -> Option<(String, Properties)> {
        self.find_device_on_adapter(address_, None)
    }

    fn find_device_on_adapter(
        &self,
        address_: &str,
        adapter: Option<&str>,
    ) -> Option<(String, Properties)> {
        let address = address(address_)?;
        self.devices().into_iter().find(|(_, props)| {
            get::<String>(props, "Address").eq_ignore_ascii_case(&address)
                && adapter.is_none_or(|address| {
                    props
                        .get("Adapter")
                        .and_then(|value| value.get::<glib::variant::ObjectPath>())
                        .and_then(|path| self.properties(path.as_str(), ADAPTER))
                        .is_some_and(|props| {
                            get::<String>(&props, "Address").eq_ignore_ascii_case(address)
                        })
                })
        })
    }

    fn powered(&self) -> bool {
        let adapters = self.adapters();
        !adapters.is_empty()
            && adapters
                .iter()
                .all(|(_, props)| get::<bool>(props, "Powered"))
            && (!self.enabled("KillSwitch")
                || self
                    .rfkill
                    .borrow()
                    .values()
                    .all(|(soft, hard)| !soft && !hard))
    }

    fn hard_blocked(&self) -> bool {
        self.enabled("KillSwitch") && self.rfkill.borrow().values().any(|(_, hard)| *hard)
    }

    fn report(&self, error: impl std::fmt::Display) {
        crate::logging::write(3, &error);
        self.notify(
            "Bluetooth operation failed",
            &error.to_string(),
            "dialog-error",
        );
    }

    async fn set_property(
        &self,
        path: &str,
        interface: &str,
        key: &str,
        value: glib::Variant,
    ) -> Result<()> {
        call(
            &self.system,
            "org.bluez",
            path,
            "org.freedesktop.DBus.Properties",
            "Set",
            (interface, key, value).to_variant(),
        )
        .await?;
        Ok(())
    }

    fn launch(&self, program: &str, args: &[&str]) {
        match std::process::Command::new(program).args(args).spawn() {
            Ok(child) => {
                glib::source::child_watch_add_local(glib::Pid(child.id() as i32), |_, _| {});
            }
            Err(error) => self.report(error),
        }
    }

    fn refresh(self: &Rc<Self>) {
        self.update_airdrop();
        self.update_clipboard();
        self.update_mouse_sharing();
        self.refresh_view(None);
    }

    fn refresh_status(self: &Rc<Self>) {
        let menu = self.view.borrow().menu.clone();
        self.refresh_view(Some(menu));
    }

    fn refresh_view(&self, menu: Option<Menu>) {
        let mut next = self.render(menu);
        let previous = {
            let mut current = self.view.borrow_mut();
            if !Rc::ptr_eq(&current.menu, &next.menu) && current.menu == next.menu {
                next.menu = current.menu.clone();
            }
            std::mem::replace(&mut *current, next.clone())
        };
        self.update_tray(&next, &previous);
        for (changed, interface, signal, parameters) in [
            (
                next.icon != previous.icon,
                "StatusIcon",
                "IconNameChanged",
                (&next.icon,).to_variant(),
            ),
            (
                next.title != previous.title,
                "StatusIcon",
                "ToolTipTitleChanged",
                (&next.title,).to_variant(),
            ),
            (
                next.text != previous.text,
                "StatusIcon",
                "ToolTipTextChanged",
                (&next.text,).to_variant(),
            ),
            (
                next.visible != previous.visible,
                "StatusIcon",
                "VisibilityChanged",
                (next.visible,).to_variant(),
            ),
            (
                next.powered != previous.powered,
                "PowerManager",
                "BluetoothStatusChanged",
                (next.powered,).to_variant(),
            ),
        ] {
            if changed {
                self.emit(interface, signal, &parameters);
            }
        }
        if !Rc::ptr_eq(&next.menu, &previous.menu) {
            let rows = next
                .menu
                .iter()
                .map(|row| row.wire(true))
                .collect::<Vec<_>>();
            self.emit("Menu", "MenuChanged", &(rows,).to_variant());
        }
    }

    fn emit(&self, interface: &str, signal: &str, parameters: &glib::Variant) {
        let mut interfaces = vec![NAME.to_string()];
        if !interface.is_empty() {
            interfaces.push(format!("{NAME}.{interface}"));
        }
        for interface in interfaces {
            if let Err(error) =
                self.session
                    .emit_signal(None, PATH, &interface, signal, Some(parameters))
            {
                crate::logging::write(3, error);
            }
        }
    }

    fn load_snapshot(reply: &glib::Variant) -> Result<Objects> {
        let values: HashMap<glib::variant::ObjectPath, Interfaces> = reply
            .child_value(0)
            .get()
            .ok_or("invalid BlueZ object snapshot")?;
        Ok(values
            .into_iter()
            .map(|(path, interfaces)| (path.to_string(), interfaces))
            .collect())
    }

    fn watch_bluez(self: &Rc<Self>) {
        self.system.signal_subscribe(
            Some("org.bluez"),
            Some("org.freedesktop.DBus.ObjectManager"),
            None,
            Some("/"),
            None,
            gio::DBusSignalFlags::NONE,
            |_, sender, _, _, member, args| {
                with_app(|app| {
                    if *app.bluez_owner.borrow() != sender {
                        return;
                    }
                    match member {
                        "InterfacesAdded" => {
                            if let Some((path, interfaces)) =
                                args.get::<(glib::variant::ObjectPath, Interfaces)>()
                            {
                                app.cache_ordering
                                    .borrow_mut()
                                    .record(bluez_cache::Change::Added(
                                        path.to_string(),
                                        interfaces.clone(),
                                    ));
                                let battery_only =
                                    interfaces.len() == 1 && interfaces.contains_key(BATTERY);
                                let seen = interfaces.get(DEVICE).cloned();
                                app.objects
                                    .borrow_mut()
                                    .entry(path.to_string())
                                    .or_default()
                                    .extend(interfaces);
                                if battery_only {
                                    app.refresh_status();
                                    return;
                                }
                                app.update_autoconnect();
                                if let Some(props) = seen {
                                    app.connections.observed(&app, path.as_str(), &props);
                                    app.observe_ble_pairing(path.as_str(), &props);
                                }
                            }
                        }
                        "InterfacesRemoved" => {
                            if let Some((path, interfaces)) =
                                args.get::<(glib::variant::ObjectPath, Vec<String>)>()
                            {
                                app.cache_ordering.borrow_mut().record(
                                    bluez_cache::Change::Removed(
                                        path.to_string(),
                                        interfaces.clone(),
                                    ),
                                );
                                if interfaces.iter().any(|interface| {
                                    interface == ADAPTER || interface == "org.bluez.NetworkServer1"
                                }) {
                                    app.sharing.registered.borrow_mut().remove(path.as_str());
                                    app.sharing
                                        .revision
                                        .set(app.sharing.revision.get().wrapping_add(1));
                                }
                                if interfaces.iter().any(|interface| interface == ADAPTER) {
                                    app.proximity_lock.radio_changed();
                                    app.connections.forget_adapter(path.as_str());
                                }
                                if interfaces.iter().any(|interface| interface == DEVICE) {
                                    app.connections.forget(path.as_str());
                                    app.forget_proximity_device(path.as_str());
                                }
                                let battery_only =
                                    interfaces.len() == 1 && interfaces[0] == BATTERY;
                                if let Some(object) =
                                    app.objects.borrow_mut().get_mut(path.as_str())
                                {
                                    for interface in interfaces {
                                        object.remove(&interface);
                                    }
                                }
                                if battery_only {
                                    app.refresh_status();
                                    return;
                                }
                            }
                        }
                        _ => return,
                    }
                    app.update_ble_pairing();
                    app.update_extensions();
                    app.refresh();
                    app.update_autoconnect();
                    app.update_wakelock();
                    app.update_network();
                });
            },
        );
        self.system.signal_subscribe(
            Some("org.bluez"),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            |_, sender, path, _, _, args| {
                with_app(|app| {
                    if *app.bluez_owner.borrow() != sender {
                        return;
                    }
                    let Some((interface, changed, invalidated)) =
                        args.get::<(String, Properties, Vec<String>)>()
                    else {
                        return;
                    };
                    app.cache_ordering
                        .borrow_mut()
                        .record(bluez_cache::Change::Properties(
                            path.into(),
                            interface.clone(),
                            changed.clone(),
                            invalidated.clone(),
                        ));
                    // Discovery reports feed auto-connect but do not change the tray or extensions.
                    let scan_only = interface == DEVICE
                        && invalidated.is_empty()
                        && changed.keys().all(|key| {
                            matches!(
                                key.as_str(),
                                "RSSI"
                                    | "TxPower"
                                    | "ManufacturerData"
                                    | "ServiceData"
                                    | "AdvertisingData"
                                    | "AdvertisingFlags"
                            )
                        });
                    let air_capability = if scan_only
                        && app.enabled("AirDrop")
                        && changed.contains_key("ManufacturerData")
                    {
                        app.objects
                            .borrow()
                            .get(path)
                            .and_then(|object| object.get(DEVICE))
                            .filter(|props| {
                                get::<bool>(props, "Paired") && get::<bool>(props, "Connected")
                            })
                            .map(|props| app.airdrop_peer_supported(path, props))
                    } else {
                        None
                    };
                    let old = if interface == DEVICE && !scan_only {
                        app.properties(path, &interface).unwrap_or_default()
                    } else {
                        Properties::new()
                    };
                    {
                        let mut objects = app.objects.borrow_mut();
                        let props = objects
                            .entry(path.into())
                            .or_default()
                            .entry(interface.clone())
                            .or_default();
                        props.extend(changed.clone());
                        for key in &invalidated {
                            props.remove(key);
                        }
                    }
                    if interface == BATTERY {
                        app.refresh_status();
                    } else {
                        if interface == ADAPTER
                            && (changed.contains_key("Powered")
                                || invalidated.iter().any(|key| key == "Powered"))
                        {
                            app.proximity_lock.radio_changed();
                            app.connections.forget_adapter(path);
                            app.update_network();
                        }
                        if interface == DEVICE {
                            app.connections.observed(&app, path, &changed);
                            if scan_only {
                                if air_capability.is_some_and(|previous| {
                                    app.properties(path, DEVICE).is_some_and(|props| {
                                        previous != app.airdrop_peer_supported(path, &props)
                                    })
                                }) {
                                    app.refresh();
                                }
                                return;
                            }
                            app.observe_ble_pairing(path, &changed);
                        }
                        if interface == "org.bluez.GattCharacteristic1"
                            && invalidated.is_empty()
                            && changed.len() == 1
                            && changed.contains_key("Value")
                        {
                            if app.extension_value(path, &interface, &changed) {
                                app.refresh();
                            }
                            return;
                        }
                        app.update_ble_pairing();
                        app.device_changed(path, &interface, &old, &changed);
                        app.extension_value(path, &interface, &changed);
                        if interface != "org.bluez.GattCharacteristic1"
                            || changed.contains_key("Flags")
                            || changed.contains_key("Notifying")
                        {
                            app.update_extensions();
                        }
                        app.refresh();
                        if interface == ADAPTER
                            && changed.contains_key("Alias")
                            && app.ble_pairing_adapter().as_deref() != Some(path)
                        {
                            app.update_autoconnect_adverts();
                        }
                        if (interface == ADAPTER && changed.contains_key("Powered"))
                            || interface == "org.bluez.LEAdvertisingManager1"
                            || (interface == DEVICE
                                && [
                                    "Paired", "Trusted", "Blocked", "Name", "Icon", "Modalias",
                                    "UUIDs", "Adapter",
                                ]
                                .iter()
                                .any(|key| changed.contains_key(*key)))
                        {
                            app.update_autoconnect();
                        }
                    }
                    if !invalidated.is_empty() {
                        let versions: Vec<_> = invalidated
                            .iter()
                            .map(|key| {
                                (
                                    key.clone(),
                                    app.cache_ordering
                                        .borrow()
                                        .property_version(path, &interface, key),
                                )
                            })
                            .collect();
                        let app = app.clone();
                        let path = path.to_string();
                        spawn(async move {
                            let owner = app.bluez_owner.borrow().clone();
                            let reply = call(
                                &app.system,
                                &owner,
                                &path,
                                "org.freedesktop.DBus.Properties",
                                "GetAll",
                                (&interface,).to_variant(),
                            )
                            .await?;
                            if *app.bluez_owner.borrow() == owner
                                && app.properties(&path, &interface).is_some()
                            {
                                let props = reply
                                    .child_value(0)
                                    .get::<Properties>()
                                    .ok_or("invalid BlueZ properties")?;
                                let current = app.properties(&path, &interface).unwrap_or_default();
                                let props: Properties = versions
                                    .into_iter()
                                    .filter_map(|(key, version)| {
                                        if current.contains_key(&key)
                                            || app
                                                .cache_ordering
                                                .borrow()
                                                .property_version(&path, &interface, &key)
                                                != version
                                        {
                                            return None;
                                        }
                                        props.get(&key).cloned().map(|value| (key, value))
                                    })
                                    .collect();
                                app.cache_ordering.borrow_mut().record(
                                    bluez_cache::Change::Properties(
                                        path.clone(),
                                        interface.clone(),
                                        props.clone(),
                                        vec![],
                                    ),
                                );
                                if let Some(current) = app
                                    .objects
                                    .borrow_mut()
                                    .get_mut(&path)
                                    .and_then(|object| object.get_mut(&interface))
                                {
                                    current.extend(props);
                                }
                                if interface == BATTERY {
                                    app.refresh_status();
                                } else {
                                    app.update_extensions();
                                    app.update_network();
                                    app.refresh();
                                }
                            }
                            Ok(())
                        });
                    }
                });
            },
        );
        gio::bus_watch_name_on_connection(
            &self.system,
            "org.bluez",
            gio::BusNameWatcherFlags::NONE,
            |_, _, owner| {
                let owner = owner.to_string();
                with_app(|app| {
                    app.connections.clear();
                    *app.bluez_owner.borrow_mut() = owner.clone();
                    let generation = app.cache_ordering.borrow_mut().begin_snapshot();
                    spawn(async move {
                        let snapshot = call(
                            &app.system,
                            &owner,
                            "/",
                            "org.freedesktop.DBus.ObjectManager",
                            "GetManagedObjects",
                            ().to_variant(),
                        )
                        .await
                        .inspect_err(|_| {
                            app.cache_ordering.borrow_mut().cancel_snapshot(generation);
                        })?;
                        if *app.bluez_owner.borrow() != owner {
                            return Ok(());
                        }
                        let snapshot = Self::load_snapshot(&snapshot).inspect_err(|_| {
                            app.cache_ordering.borrow_mut().cancel_snapshot(generation);
                        })?;
                        let Some(snapshot) = app
                            .cache_ordering
                            .borrow_mut()
                            .finish_snapshot(generation, snapshot)
                        else {
                            return Ok(());
                        };
                        *app.objects.borrow_mut() = snapshot;
                        app.update_extensions();
                        app.refresh();
                        app.update_autoconnect();
                        app.update_wakelock();
                        app.update_network();
                        if app.enabled("AuthAgent") {
                            app.register_agent().await?;
                        }
                        Ok(())
                    });
                });
            },
            |_, _| {
                with_app(|app| {
                    app.connections.clear();
                    app.proximity_lock.radio_changed();
                    app.bluez_owner.borrow_mut().clear();
                    app.cache_ordering.borrow_mut().reset();
                    app.objects.borrow_mut().clear();
                    app.sharing.registered.borrow_mut().clear();
                    app.update_extensions();
                    app.update_network();
                    app.bluez_agent_lost();
                    app.refresh();
                    app.update_autoconnect();
                    app.update_wakelock();
                });
            },
        );
    }
}

pub fn run() -> Result<()> {
    let mut inspect = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--inspect" => inspect = true,
            "--syslog" => crate::logging::SYSLOG.store(true, std::sync::atomic::Ordering::Relaxed),
            "--loglevel" => {
                let level = match args
                    .next()
                    .ok_or("--loglevel requires a value")?
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "critical" => 2,
                    "error" => 3,
                    "debug" => 7,
                    "info" => 6,
                    _ => 4,
                };
                crate::logging::LEVEL.store(level, std::sync::atomic::Ordering::Relaxed);
            }
            "-h" | "--help" => {
                println!("blueman.rs [--inspect] [--loglevel LEVEL] [--syslog]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    let session = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)?;
    let system = gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>)?;
    let application = gio::Application::new(Some(NAME), gio::ApplicationFlags::FLAGS_NONE);
    if !inspect {
        application.register(None::<&gio::Cancellable>)?;
        if application.is_remote() {
            return Err(
                "blueman-applet is already running; stop it before starting this replacement"
                    .into(),
            );
        }
        gtk::init()?;
    }
    let settings = [
        ("general", "org.blueman.general"),
        ("autoconnect", "org.blueman.plugins.autoconnect"),
        ("recent", "org.blueman.plugins.recentconns"),
        ("serial", "org.blueman.plugins.serialmanager"),
        ("discovery", "org.blueman.plugins.discvmanager"),
        ("standard", "org.blueman.plugins.standarditems"),
        ("network", "org.blueman.network"),
        ("transfer", "org.blueman.transfer"),
    ]
    .into_iter()
    .map(|(key, schema)| (key, Settings::new(schema)))
    .collect();
    let app = Rc::new(App {
        session,
        system,
        application,
        loop_: glib::MainLoop::new(None, false),
        objects: RefCell::new(Objects::new()),
        cache_ordering: RefCell::new(bluez_cache::Ordering::default()),
        bluez_owner: RefCell::new(String::new()),
        settings,
        enabled: RefCell::new(BTreeSet::new()),
        view: RefCell::new(View::default()),
        device_menu_ids: RefCell::new(BTreeMap::new()),
        pending_power: Cell::new(false),
        rfkill: RefCell::new(BTreeMap::new()),
        rfkill_monitor: RefCell::new(None),
        timers: RefCell::new(HashMap::new()),
        connections: connection::Connections::default(),
        proximity_lock: proximity_lock::ProximityLock::load(),
        autoconnect_adverts: autoconnect_advert::Advertisements::default(),
        ble_pairing: RefCell::new(None),
        ble_pairing_alias: RefCell::new(None),
        ble_pairing_seen: RefCell::new(BTreeSet::new()),
        agent: agent::Agent::default(),
        transfer: transfer::Transfers::default(),
        serial: serial::Serial::default(),
        extensions: extensions::Extensions::startup(inspect),
        sharing: network::sharing::Sharing::default(),
        airdrop: airdrop::AirDrop::default(),
        clipboard: clipboard::Sharing::default(),
        mouse: mouse::Sharing::default(),
        inhibition: Cell::new(0),
        plugin_window: RefCell::new(None),
        tray: RefCell::new(None),
    });
    app.read_enabled();
    if inspect {
        let snapshot = app.system.call_sync(
            Some("org.bluez"),
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )?;
        *app.objects.borrow_mut() = App::load_snapshot(&snapshot)?;
        println!(
            "Enabled plugins: {:?}\nAdapters: {}\nDevices: {}\nPowered: {}\nMenu: {:#?}",
            app.enabled.borrow(),
            app.adapters().len(),
            app.devices().len(),
            app.powered(),
            app.render(None).menu
        );
        return Ok(());
    }
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    let quit = gio::SimpleAction::new("Quit", None);
    quit.connect_activate(|_, _| with_app(|app| app.loop_.quit()));
    app.application.add_action(&quit);
    let _hold = app.application.hold();
    app.register_dbus()?;
    app.export_agent()?;
    app.watch_tray();
    app.watch_bluez();
    app.watch_autoconnect_resume();
    app.watch_proximity_lock();
    app.watch_ancs();
    app.watch_rfkill();
    app.watch_transfers()?;
    app.watch_settings();
    app.watch_profile_database();
    app.watch_network();
    app.watch_airdrop_service();
    app.watch_clipboard();
    app.watch_mouse_sharing();
    app.refresh();
    glib::source::unix_signal_add_local(1, || {
        with_app(|app| app.schedule_profile_reload());
        glib::ControlFlow::Continue
    });
    for signal in [2, 15] {
        glib::source::unix_signal_add_local(signal, || {
            with_app(|app| app.loop_.quit());
            glib::ControlFlow::Break
        });
    }
    app.loop_.run();
    app.shutdown();
    Ok(())
}
