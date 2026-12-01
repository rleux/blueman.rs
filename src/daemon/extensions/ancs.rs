use super::ancs_protocol::{request, Attributes, Decoder, Event};
use super::*;
use std::time::Duration;

const SERVICE: &str = "org.bluez.GattService1";
const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";
const UUID: &str = "7905f431-b5ce-4e99-a40f-4b1e122d00d0";
const SOURCE: &str = "9fbf120d-6301-42d9-8c58-25e699a21dbd";
const DATA: &str = "22eac6e9-24d6-4bb5-be44-b36ace7c7bfb";
const CONTROL: &str = "69d1d8f3-45e1-49a8-9821-9bbdfdaad9d9";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const NOTIFICATION_PATH: &str = "/org/freedesktop/Notifications";
const MAX_NOTIFICATIONS: usize = 64;

#[derive(Default)]
pub(super) struct Ancs {
    sessions: RefCell<BTreeMap<String, Rc<Phone>>>,
}

#[derive(Clone)]
struct Desktop {
    owner: String,
    id: u32,
}

struct Entry {
    event: Event,
    revision: Rc<()>,
    identity: Rc<()>,
    desktop: Option<Desktop>,
    actions: BTreeMap<String, u8>,
    dismissed: bool,
}

struct Phone {
    source: GattSession<()>,
    data: Option<GattSession<std::result::Result<Attributes, String>>>,
    alive: Cell<bool>,
    running: Cell<bool>,
    ready: Cell<bool>,
    decoder: RefCell<Option<Decoder>>,
    entries: RefCell<BTreeMap<u32, Entry>>,
    pending: RefCell<BTreeSet<u32>>,
    error: RefCell<Option<String>>,
    notifying_owner: RefCell<Option<String>>,
    closed_during_notify: RefCell<BTreeMap<u32, u32>>,
}

impl Phone {
    fn check_alive(&self) -> Result<()> {
        if self.alive.get() {
            Ok(())
        } else {
            Err("ANCS connection was closed".into())
        }
    }

    fn current(&self, uid: u32, revision: &Rc<()>) -> bool {
        self.alive.get()
            && self
                .entries
                .borrow()
                .get(&uid)
                .is_some_and(|entry| Rc::ptr_eq(&entry.revision, revision) && !entry.dismissed)
    }

    fn retire(&self) {
        self.alive.set(false);
        if let Some(data) = &self.data {
            data.cancel_queries();
        }
    }

    async fn attributes(&self, bus: &gio::DBusConnection, event: Event) -> Result<Attributes> {
        let Some(data) = &self.data else {
            return Ok(Attributes {
                app: String::new(),
                title: "iPhone notification".into(),
                subtitle: String::new(),
                message: "Notification details are unavailable on this device.".into(),
                actions: Default::default(),
            });
        };
        *self.decoder.borrow_mut() = Some(Decoder::new(event.uid, event.flags));
        let result = data
            .query(
                bus,
                0,
                &request(event.uid, event.flags),
                Duration::from_secs(5),
                "ANCS attribute request timed out",
            )
            .await;
        self.decoder.borrow_mut().take();
        Ok(result??)
    }
}

fn failure(error: &dyn std::error::Error) -> &'static str {
    let text = error.to_string();
    if text.contains("NotAuthorized")
        || text.contains("NotPermitted")
        || text.contains("Authentication")
    {
        "Allow notification sharing on the iPhone, then retry."
    } else if text.contains("NotConnected") || text.ends_with(": Not connected") {
        "ANCS needs an established BLE connection. Connect the iPhone, then retry."
    } else if text.contains("NameHasNoOwner") || text.contains("ServiceUnknown") {
        "The desktop notification service is unavailable; retry when it is running."
    } else if text.contains("timed out") {
        "ANCS response timed out; retry to reset the notification session."
    } else {
        "ANCS setup or notification delivery failed; retry to reset the session."
    }
}

async fn close(bus: &gio::DBusConnection, desktop: Desktop) {
    let _ = call(
        bus,
        &desktop.owner,
        NOTIFICATION_PATH,
        NOTIFICATIONS,
        "CloseNotification",
        (desktop.id,).to_variant(),
    )
    .await;
}

impl App {
    pub(crate) fn watch_ancs(&self) {
        self.session.signal_subscribe(
            Some(NOTIFICATIONS),
            Some(NOTIFICATIONS),
            Some("NotificationClosed"),
            Some(NOTIFICATION_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            |_, sender, _, _, _, args| {
                let Some((id, reason)) = args.get::<(u32, u32)>() else {
                    return;
                };
                with_app(|app| {
                    for phone in app.extensions.ancs.sessions.borrow().values() {
                        if phone.notifying_owner.borrow().as_deref() == Some(sender)
                            && phone.closed_during_notify.borrow().len() < MAX_NOTIFICATIONS
                        {
                            phone.closed_during_notify.borrow_mut().insert(id, reason);
                        }
                        for entry in phone.entries.borrow_mut().values_mut() {
                            if entry
                                .desktop
                                .as_ref()
                                .is_some_and(|desktop| desktop.owner == sender && desktop.id == id)
                            {
                                entry.desktop = None;
                                entry.actions.clear();
                                if reason == 2 {
                                    entry.dismissed = true;
                                }
                            }
                        }
                    }
                });
            },
        );
        self.session.signal_subscribe(
            Some(NOTIFICATIONS),
            Some(NOTIFICATIONS),
            Some("ActionInvoked"),
            Some(NOTIFICATION_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            |_, sender, _, _, _, args| {
                let Some((id, key)) = args.get::<(u32, String)>() else {
                    return;
                };
                with_app(|app| {
                    if !app.enabled("ANCS") {
                        return;
                    }
                    let selected =
                        app.extensions
                            .ancs
                            .sessions
                            .borrow()
                            .values()
                            .find_map(|phone| {
                                if !phone.alive.get() || phone.data.is_none() {
                                    return None;
                                }
                                phone
                                    .entries
                                    .borrow_mut()
                                    .iter_mut()
                                    .find_map(|(&uid, entry)| {
                                        let matches = entry
                                            .desktop
                                            .as_ref()
                                            .is_some_and(|d| d.owner == sender && d.id == id);
                                        if !matches || entry.dismissed {
                                            return None;
                                        }
                                        let action = *entry.actions.get(&key)?;
                                        // A click consumes both buttons, preventing duplicate remote actions.
                                        entry.actions.clear();
                                        Some((phone.clone(), uid, entry.revision.clone(), action))
                                    })
                            });
                    let Some((phone, uid, revision, action)) = selected else {
                        return;
                    };
                    let app = app.clone();
                    spawn(async move {
                        let Some(data) = phone.data.as_ref() else {
                            return Ok(());
                        };
                        let current = phone.entries.borrow().get(&uid).is_some_and(|entry| {
                            Rc::ptr_eq(&entry.revision, &revision)
                                && entry.event.flags & (8 << action) != 0
                        });
                        // Closing the desktop popup after its click must not cancel the action.
                        if !app.enabled("ANCS")
                            || !phone.alive.get()
                            || !current
                            || *app.bluez_owner.borrow() != data.owner
                        {
                            return Ok(());
                        }
                        let mut command = vec![2];
                        command.extend(uid.to_le_bytes());
                        command.push(action);
                        if let Err(error) = data.write(&app.system, &command).await {
                            app.report(format!("iPhone notification action failed: {error}"));
                        }
                        Ok(())
                    });
                });
            },
        );
    }

    pub(super) fn update_ancs(self: &Rc<Self>) {
        let owner = self.bluez_owner.borrow().clone();
        let mut found = BTreeMap::new();
        if self.enabled("ANCS") && !owner.is_empty() {
            let objects = self.objects.borrow();
            for (path, interfaces) in objects.iter() {
                let Some(service) = interfaces.get(SERVICE) else {
                    continue;
                };
                if !get::<String>(service, "UUID").eq_ignore_ascii_case(UUID) {
                    continue;
                }
                let Some(device) = service
                    .get("Device")
                    .and_then(|v| v.get::<glib::variant::ObjectPath>())
                else {
                    continue;
                };
                let Some(props) = objects.get(device.as_str()).and_then(|i| i.get(DEVICE)) else {
                    continue;
                };
                if !get::<bool>(props, "Connected")
                    || get::<bool>(props, "Blocked")
                    || !(get::<bool>(props, "Paired") || get::<bool>(props, "Trusted"))
                {
                    continue;
                }
                if self.ble_pairing_blocks(device.as_str(), props) {
                    continue;
                }
                let mut source = None;
                let mut data = None;
                let mut control = None;
                for (child, interfaces) in objects.iter() {
                    let Some(c) = interfaces.get(CHARACTERISTIC) else {
                        continue;
                    };
                    if c.get("Service")
                        .and_then(|v| v.get::<glib::variant::ObjectPath>())
                        .as_ref()
                        .map(|p| p.as_str())
                        != Some(path.as_str())
                    {
                        continue;
                    }
                    let flags = get::<Vec<String>>(c, "Flags");
                    let uuid = get::<String>(c, "UUID");
                    if uuid.eq_ignore_ascii_case(SOURCE) && flags.iter().any(|f| f == "notify") {
                        source = Some(child.clone());
                    }
                    if uuid.eq_ignore_ascii_case(DATA) && flags.iter().any(|f| f == "notify") {
                        data = Some(child.clone());
                    }
                    if uuid.eq_ignore_ascii_case(CONTROL) && flags.iter().any(|f| f == "write") {
                        control = Some(child.clone());
                    }
                }
                if let Some(source) = source {
                    found.insert(device.to_string(), (source, data.zip(control)));
                }
            }
        }
        let mut sessions = self.extensions.ancs.sessions.borrow_mut();
        for (device, phone) in sessions.iter() {
            let keep = found.get(device).is_some_and(|(source, data)| {
                phone.alive.get()
                    && phone.source.owner == owner
                    && phone.source.rx == *source
                    && (!phone.ready.get()
                        || (self.gatt_notifying(&phone.source.rx)
                            && phone
                                .data
                                .as_ref()
                                .is_none_or(|data| self.gatt_notifying(&data.rx))))
                    && phone.data.as_ref().map(|link| (&link.rx, &link.tx))
                        == data.as_ref().map(|(rx, tx)| (rx, tx))
            });
            if !keep && phone.alive.get() {
                phone.retire();
                if !phone.running.replace(true) {
                    let app = self.clone();
                    let device = device.clone();
                    let phone = phone.clone();
                    spawn(async move {
                        app.finish_ancs(&device, &phone).await;
                        Ok(())
                    });
                }
            }
        }
        for (device, (source, data)) in found {
            if sessions.contains_key(&device) {
                continue;
            }
            let phone = Rc::new(Phone {
                source: GattSession::new(owner.clone(), source.clone(), source, "ANCS"),
                data: data.map(|(rx, tx)| GattSession::new(owner.clone(), rx, tx, "ANCS")),
                alive: Cell::new(true),
                running: Cell::new(true),
                ready: Cell::new(false),
                decoder: RefCell::default(),
                entries: RefCell::default(),
                pending: RefCell::default(),
                error: RefCell::default(),
                notifying_owner: RefCell::default(),
                closed_during_notify: RefCell::default(),
            });
            sessions.insert(device.clone(), phone.clone());
            let app = self.clone();
            spawn(async move {
                let result: Result<()> = async {
                    if let Some(data) = &phone.data {
                        app.subscribe_gatt(&device, &phone.alive, data).await?;
                    }
                    phone.check_alive()?;
                    // Data Source and the event queue must be ready before subscribing here.
                    app.subscribe_gatt(&device, &phone.alive, &phone.source)
                        .await?;
                    phone.check_alive()?;
                    phone.ready.set(true);
                    app.drain_ancs(&device, &phone).await
                }
                .await;
                if let Err(error) = result {
                    if phone.alive.get() {
                        *phone.error.borrow_mut() = Some(failure(error.as_ref()).into());
                    }
                }
                app.finish_ancs(&device, &phone).await;
                Ok(())
            });
        }
    }

    async fn finish_ancs(self: &Rc<Self>, device: &str, phone: &Rc<Phone>) {
        if !phone.alive.get() {
            let source = &phone.source;
            if source.invalidate() {
                let _ = call(
                    &self.system,
                    &source.owner,
                    &source.rx,
                    CHARACTERISTIC,
                    "StopNotify",
                    ().to_variant(),
                )
                .await;
            }
            if let Some(data) = &phone.data {
                if data.invalidate() {
                    let _ = call(
                        &self.system,
                        &data.owner,
                        &data.rx,
                        CHARACTERISTIC,
                        "StopNotify",
                        ().to_variant(),
                    )
                    .await;
                }
            }
            let desktops: Vec<_> = phone
                .entries
                .borrow_mut()
                .values_mut()
                .filter_map(|entry| entry.desktop.take())
                .collect();
            for desktop in desktops {
                close(&self.session, desktop).await;
            }
            phone.entries.borrow_mut().clear();
            phone.pending.borrow_mut().clear();
            self.extensions.ancs.sessions.borrow_mut().remove(device);
            self.update_ancs();
        } else {
            phone.running.set(false);
        }
        self.refresh();
    }

    async fn drain_ancs(&self, device: &str, phone: &Phone) -> Result<()> {
        loop {
            phone.check_alive()?;
            let next = phone.pending.borrow_mut().pop_first();
            let Some(uid) = next else { return Ok(()) };
            let Some((event, revision, identity)) = phone
                .entries
                .borrow()
                .get(&uid)
                .filter(|entry| !entry.dismissed)
                .map(|entry| (entry.event, entry.revision.clone(), entry.identity.clone()))
            else {
                continue;
            };
            let attributes = phone.attributes(&self.system, event).await?;
            if !phone.current(uid, &revision) {
                continue;
            }
            let owner = call(
                &self.session,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                (NOTIFICATIONS,).to_variant(),
            )
            .await?
            .get::<(String,)>()
            .ok_or("Desktop notification service is unavailable")?
            .0;
            if !phone.current(uid, &revision) {
                continue;
            }
            let old = phone
                .entries
                .borrow()
                .get(&uid)
                .and_then(|entry| entry.desktop.clone());
            let replacement = old
                .as_ref()
                .filter(|desktop| desktop.owner == owner)
                .map_or(0, |d| d.id);
            let alias = self
                .properties(device, DEVICE)
                .map(|p| get::<String>(&p, "Alias"))
                .unwrap_or_else(|| "iPhone".into());
            let app_name = if attributes.app.is_empty() {
                alias
            } else {
                format!("{alias} • {}", attributes.app)
            };
            let title = if attributes.title.is_empty() {
                "iPhone notification"
            } else {
                &attributes.title
            };
            let body = [attributes.subtitle, attributes.message]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(|s| glib::markup_escape_text(&s).to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let mut actions = BTreeMap::new();
            let mut buttons = Vec::new();
            for (action, label) in attributes.actions.into_iter().enumerate() {
                if !label.trim().is_empty() {
                    let key = glib::uuid_string_random().to_string();
                    actions.insert(key.clone(), action as u8);
                    buttons.extend([key, label]);
                }
            }
            phone.closed_during_notify.borrow_mut().clear();
            *phone.notifying_owner.borrow_mut() = Some(owner.clone());
            let result = call(
                &self.session,
                &owner,
                NOTIFICATION_PATH,
                NOTIFICATIONS,
                "Notify",
                (
                    app_name,
                    replacement,
                    "phone",
                    title,
                    body,
                    buttons,
                    HashMap::from([
                        ("transient", true.to_variant()),
                        (
                            "suppress-sound",
                            (event.flags & 5 != 0 || event.kind == 1).to_variant(),
                        ),
                        (
                            "urgency",
                            (if event.flags & 2 != 0 { 2u8 } else { 1u8 }).to_variant(),
                        ),
                    ]),
                    -1i32,
                )
                    .to_variant(),
            )
            .await;
            phone.notifying_owner.borrow_mut().take();
            let id = result?
                .get::<(u32,)>()
                .ok_or("Invalid desktop notification reply")?
                .0;
            let closed = phone.closed_during_notify.borrow_mut().remove(&id);
            let desktop = Desktop { owner, id };
            let retained = phone.alive.get()
                && phone
                    .entries
                    .borrow()
                    .get(&uid)
                    .is_some_and(|entry| Rc::ptr_eq(&entry.identity, &identity));
            if retained {
                let mut entries = phone.entries.borrow_mut();
                let entry = entries.get_mut(&uid).unwrap();
                // A modified event during Notify keeps the ID for the queued replacement.
                if closed == Some(2) {
                    entry.dismissed = true;
                }
                if closed.is_none() {
                    entry.desktop = Some(desktop);
                    if Rc::ptr_eq(&entry.revision, &revision) {
                        entry.actions = actions;
                    }
                }
            } else if closed.is_none() {
                close(&self.session, desktop).await;
            }
        }
    }

    pub(super) fn ancs_value(self: &Rc<Self>, path: &str, interface: &str, changed: &Properties) {
        if interface != CHARACTERISTIC {
            return;
        }
        let Some(value) = changed.get("Value").and_then(|v| v.get::<Vec<u8>>()) else {
            return;
        };
        let phones: Vec<_> = self
            .extensions
            .ancs
            .sessions
            .borrow()
            .iter()
            .map(|(d, p)| (d.clone(), p.clone()))
            .collect();
        for (device, phone) in phones {
            if !phone.alive.get() {
                continue;
            }
            if phone.data.as_ref().is_some_and(|link| link.rx == path) {
                let result = phone.decoder.borrow_mut().as_mut().map(|d| d.feed(&value));
                match result {
                    Some(Ok(Some(attributes))) => {
                        phone.decoder.borrow_mut().take();
                        phone.data.as_ref().unwrap().deliver(0, Ok(attributes));
                    }
                    Some(Err(error)) => {
                        phone.decoder.borrow_mut().take();
                        phone.data.as_ref().unwrap().deliver(0, Err(error));
                    }
                    _ => {}
                }
                continue;
            }
            if phone.source.rx != path {
                continue;
            }
            let Some(event) = Event::parse(&value) else {
                continue;
            };
            if event.kind == 2 {
                phone.pending.borrow_mut().remove(&event.uid);
                let removed = phone.entries.borrow_mut().remove(&event.uid);
                if let Some(desktop) = removed.and_then(|entry| entry.desktop) {
                    let bus = self.session.clone();
                    spawn(async move {
                        close(&bus, desktop).await;
                        Ok(())
                    });
                }
                continue;
            }
            // An action flag (including dismiss-only) does not make the replay new.
            if event.kind == 0 && event.flags & 4 != 0 {
                continue;
            }
            {
                let mut entries = phone.entries.borrow_mut();
                if !entries.contains_key(&event.uid) && entries.len() >= MAX_NOTIFICATIONS {
                    continue;
                }
                let entry = entries.entry(event.uid).or_insert_with(|| Entry {
                    event,
                    revision: Rc::new(()),
                    identity: Rc::new(()),
                    desktop: None,
                    actions: BTreeMap::new(),
                    dismissed: false,
                });
                entry.event = event;
                entry.actions.clear();
                entry.revision = Rc::new(());
                if !entry.dismissed {
                    phone.pending.borrow_mut().insert(event.uid);
                }
            }
            if phone.error.borrow().is_none() && !phone.running.replace(true) {
                let app = self.clone();
                spawn(async move {
                    if let Err(error) = app.drain_ancs(&device, &phone).await {
                        if phone.alive.get() {
                            *phone.error.borrow_mut() = Some(failure(error.as_ref()).into());
                        }
                    }
                    app.finish_ancs(&device, &phone).await;
                    Ok(())
                });
            }
        }
    }

    pub(crate) async fn retry_ancs(self: &Rc<Self>, device: &str) -> Result<()> {
        let phone = self.extensions.ancs.sessions.borrow().get(device).cloned();
        let Some(phone) = phone else {
            return self.activate_gatt_service(device, "ANCS", UUID).await;
        };
        if !self.enabled("ANCS") || !phone.alive.get() {
            return Err("ANCS is disabled or disconnected".into());
        }
        phone.retire();
        if !phone.running.replace(true) {
            self.finish_ancs(device, &phone).await;
        }
        Ok(())
    }

    pub(super) fn ancs_rows(&self) -> Vec<(String, Row)> {
        let mut rows: Vec<_> = self
            .extensions
            .ancs
            .sessions
            .borrow()
            .iter()
            .filter(|(_, p)| p.alive.get())
            .map(|(device, phone)| {
                let mut row = Row::new(0, "iPhone notifications", "phone", Action::None);
                let error = phone.error.borrow();
                let mut status = Row::new(
                    0,
                    if error.is_some() {
                        "Retry iPhone notifications"
                    } else {
                        if self
                            .properties(&phone.source.rx, CHARACTERISTIC)
                            .is_some_and(|props| get::<bool>(&props, "Notifying"))
                        {
                            "iPhone notifications enabled"
                        } else {
                            "Activating iPhone notifications…"
                        }
                    },
                    "view-refresh-symbolic",
                    if error.is_some() {
                        Action::AncsRetry(device.clone())
                    } else {
                        Action::None
                    },
                );
                status.sensitive = error.is_some() && !phone.running.get();
                row.tooltip = error.clone();
                row.children.push(status);
                (device.clone(), row)
            })
            .collect();
        if self.enabled("ANCS") {
            for (device, props) in self.devices() {
                if !get::<bool>(&props, "Connected")
                    || get::<bool>(&props, "Blocked")
                    || !(get::<bool>(&props, "Paired") || get::<bool>(&props, "Trusted"))
                    || !get::<Vec<String>>(&props, "UUIDs")
                        .iter()
                        .any(|uuid| uuid.eq_ignore_ascii_case(UUID))
                    || self.extensions.ancs.sessions.borrow().contains_key(&device)
                {
                    continue;
                }
                let mut row = Row::new(0, "iPhone notifications", "phone", Action::None);
                let mut status = Row::new(
                    0,
                    "Activate iPhone notifications",
                    "view-refresh-symbolic",
                    Action::AncsRetry(device.clone()),
                );
                status.sensitive = self.properties(&device, DEVICE).is_some_and(|props| {
                    props
                        .get("Adapter")
                        .and_then(|value| value.get::<glib::variant::ObjectPath>())
                        .and_then(|adapter| self.properties(adapter.as_str(), ADAPTER))
                        .is_some_and(|adapter| get::<bool>(&adapter, "Powered"))
                });
                row.children.push(status);
                rows.push((device, row));
            }
        }
        rows
    }
}
