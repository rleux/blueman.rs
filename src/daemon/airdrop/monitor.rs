//! Wake the receive-only AirDrop session from a BlueZ advertisement monitor.
use super::*;

const MANAGER: &str = "org.bluez.AdvertisementMonitorManager1";
const MONITOR: &str = "org.bluez.AdvertisementMonitor1";
const XML: &str = r#"<node>
<interface name="org.freedesktop.DBus.ObjectManager">
<method name="GetManagedObjects"><arg type="a{oa{sa{sv}}}" direction="out"/></method>
</interface>
<interface name="org.bluez.AdvertisementMonitor1">
<method name="Activate"/><method name="Release"/>
<method name="DeviceFound"><arg type="o" direction="in"/></method>
<method name="DeviceLost"><arg type="o" direction="in"/></method>
<property name="Type" type="s" access="read"/>
<property name="Patterns" type="a(yyay)" access="read"/>
</interface></node>"#;

pub(in crate::daemon) struct Monitor {
    bus: gio::DBusConnection,
    owner: String,
    adapter: String,
    root: glib::variant::ObjectPath,
    exports: RefCell<Vec<gio::RegistrationId>>,
    active: Cell<bool>,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        for id in self.exports.get_mut().drain(..) {
            let _ = self.bus.unregister_object(id);
        }
    }
}

fn monitor_properties() -> Properties {
    // AD type FF is manufacturer data. Apple company ID is little-endian,
    // followed by the AirDrop type and payload length.
    Properties::from([
        ("Type".into(), "or_patterns".to_variant()),
        (
            "Patterns".into(),
            vec![(0_u8, 0xff_u8, vec![0x4c_u8, 0x00, 0x05, 0x12])].to_variant(),
        ),
    ])
}

impl Monitor {
    fn export(
        bus: &gio::DBusConnection,
        owner: String,
        adapter: String,
        id: u64,
    ) -> Result<Rc<Self>> {
        let monitor = Rc::new(Self {
            bus: bus.clone(),
            owner,
            adapter,
            root: object_path(&format!("/org/blueman/airdrop/monitor{id}"))?,
            exports: RefCell::new(Vec::new()),
            active: Cell::new(false),
        });
        let path = object_path(&format!("{}/receive", monitor.root.as_str()))?;
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        let managed = BTreeMap::from([(
            path.clone(),
            Interfaces::from([(MONITOR.into(), monitor_properties())]),
        )]);
        let owner = monitor.owner.clone();
        monitor.exports.borrow_mut().push(bus.register_object(
            monitor.root.as_str(),
            &node.interfaces()[0],
            move |_, sender, _, _, _, _, invocation| {
                if sender == owner {
                    invocation.return_value(Some(&(&managed,).to_variant()));
                } else {
                    invocation.return_dbus_error(
                        "org.bluez.Error.Rejected",
                        "Only BlueZ may read the monitor",
                    );
                }
            },
            |_, _, _, _, _| ().to_variant(),
            |_, _, _, _, _, _| false,
        )?);
        let owner = monitor.owner.clone();
        let child_path = path.clone();
        let properties = monitor_properties();
        monitor.exports.borrow_mut().push(bus.register_object(
            path.as_str(),
            &node.interfaces()[1],
            move |_, sender, _, _, method, args, invocation| {
                if sender != owner {
                    invocation.return_dbus_error(
                        "org.bluez.Error.Rejected",
                        "Only BlueZ may invoke the monitor",
                    );
                    return;
                }
                invocation.return_value(Some(&().to_variant()));
                with_app(|app| {
                    let current = app.airdrop.monitor.borrow().clone();
                    let Some(monitor) = current.filter(|m| {
                        m.owner == sender
                            && *app.bluez_owner.borrow() == sender
                            && child_path.as_str().strip_suffix("/receive") == Some(m.root.as_str())
                    }) else {
                        return;
                    };
                    match method {
                        "Activate" => {
                            monitor.active.set(true);
                            eprintln!(
                                "AirDrop: Bluetooth receive trigger active on {}",
                                monitor.adapter
                            );
                        }
                        "Release" => monitor.active.set(false),
                        "DeviceFound" if monitor.active.get() => {
                            if let Some((device,)) = args.get::<(glib::variant::ObjectPath,)>() {
                                if device
                                    .as_str()
                                    .strip_prefix(monitor.adapter.as_str())
                                    .is_some_and(|path| path.starts_with("/dev_"))
                                {
                                    app.auto_receive_airdrop(device.as_str());
                                }
                            }
                        }
                        _ => {}
                    }
                });
            },
            move |_, _, _, _, name| {
                properties
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| ().to_variant())
            },
            |_, _, _, _, _, _| false,
        )?);
        Ok(monitor)
    }

    async fn request(&self, method: &str) -> Result<()> {
        call(
            &self.bus,
            &self.owner,
            &self.adapter,
            MANAGER,
            method,
            (&self.root,).to_variant(),
        )
        .await?;
        Ok(())
    }
}

impl App {
    fn is_airdrop_monitor(&self, monitor: &Rc<Monitor>) -> bool {
        self.airdrop
            .monitor
            .borrow()
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, monitor))
    }

    pub(in crate::daemon) fn update_airdrop_monitor(self: &Rc<Self>) {
        let owner = self.bluez_owner.borrow().clone();
        let adapter = (self.enabled("AirDrop") && !owner.is_empty())
            .then(|| {
                self.adapters().into_iter().find_map(|(path, props)| {
                    (get::<bool>(&props, "Powered")
                        && self.properties(&path, MANAGER).is_some_and(|p| {
                            get::<Vec<String>>(&p, "SupportedMonitorTypes")
                                .iter()
                                .any(|t| t == "or_patterns")
                        }))
                    .then_some(path)
                })
            })
            .flatten();
        if self
            .airdrop
            .monitor
            .borrow()
            .as_ref()
            .is_some_and(|current| {
                current.owner == owner && Some(&current.adapter) == adapter.as_ref()
            })
        {
            return;
        }
        let old = self.airdrop.monitor.borrow_mut().take();
        if let Some(old) = old {
            old.active.set(false);
            spawn(async move {
                let _ = old.request("UnregisterMonitor").await;
                Ok(())
            });
        }
        let Some(adapter) = adapter else { return };
        let id = self.airdrop.next.get().wrapping_add(1);
        self.airdrop.next.set(id);
        let monitor = match Monitor::export(&self.system, owner, adapter, id) {
            Ok(monitor) => monitor,
            Err(error) => {
                eprintln!("AirDrop: could not export the receive trigger: {error}");
                return;
            }
        };
        *self.airdrop.monitor.borrow_mut() = Some(monitor.clone());
        let app = self.clone();
        spawn(async move {
            if let Err(error) = monitor.request("RegisterMonitor").await {
                eprintln!("AirDrop: could not register the receive trigger: {error}");
            }
            if !app.is_airdrop_monitor(&monitor) {
                // Registration may have finished after the adapter or owner changed.
                let _ = monitor.request("UnregisterMonitor").await;
            }
            Ok(())
        });
    }
}
