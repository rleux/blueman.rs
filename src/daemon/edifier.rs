use super::edifier_protocol::*;
use super::extensions::{
    Backend, Command, DeviceIo, EdifierCodec, GattSession, Match, Profile, Progress, Session,
    Updates, Value,
};
use super::*;
use std::time::Duration;

const SERVICE: &str = "org.bluez.GattService1";
const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";

#[derive(Default)]
pub struct Edifier {
    sessions: RefCell<BTreeMap<String, Rc<Headset>>>,
    initialized: RefCell<BTreeSet<String>>,
    transactions: RefCell<BTreeSet<String>>,
}

impl Edifier {
    pub fn profile(&self, path: &str) -> Option<Rc<Profile>> {
        self.sessions
            .borrow()
            .get(path)
            .map(|headset| headset.state.profile.clone())
    }
}

struct Headset {
    state: Session,
    link: GattSession<Reply>,
    model: EdifierCodec,
    refresh_queued: Cell<bool>,
    decoder: RefCell<Decoder>,
}

impl Headset {
    async fn send(&self, system: &gio::DBusConnection, payload: &[u8]) -> Result<()> {
        self.link.send(system, &encode(self.model, payload)).await
    }

    async fn write(&self, system: &gio::DBusConnection, payload: &[u8]) -> Result<()> {
        self.link.write(system, &encode(self.model, payload)).await
    }

    async fn query(&self, system: &gio::DBusConnection, command: u8) -> Result<Reply> {
        self.link
            .query(
                system,
                command,
                &encode(self.model, &[command]),
                Duration::from_millis(self.state.profile.query_timeout_ms),
                &self.state.profile.query_timeout,
            )
            .await
    }
}

impl App {
    pub async fn edifier_command(self: &Rc<Self>, device: &str, command: Command) -> Result<()> {
        let change = match command {
            Command::Refresh => None,
            Command::PowerOff => return self.edifier_power_off(device).await,
            Command::Set(control, value) => Some((control, value)),
        };
        self.edifier_action(device, change).await
    }

    fn edifier_needs_connection(&self, device: &str) -> bool {
        self.edifier_can_initialize(device)
            && !self
                .extensions
                .edifier
                .initialized
                .borrow()
                .contains(device)
            && self.properties(device, DEVICE).is_some_and(|props| {
                !get::<bool>(&props, "Connected") || !get::<bool>(&props, "ServicesResolved")
            })
    }

    fn edifier_can_initialize(&self, device: &str) -> bool {
        if !self.enabled("Edifier") || !self.powered() {
            return false;
        }
        let objects = self.objects.borrow();
        let Some(props) = objects
            .get(device)
            .and_then(|interfaces| interfaces.get(DEVICE))
        else {
            return false;
        };
        if get::<bool>(props, "Blocked")
            || !(get::<bool>(props, "Paired") || get::<bool>(props, "Trusted"))
        {
            return false;
        }
        if self.extensions.edifier.profile(device).is_none()
            && !self.extensions.profile_entry(props).is_some_and(|entry| {
                matches!(entry.matching, super::extensions::MatchKey::Service(_))
            })
        {
            return false;
        }
        if !objects.iter().any(|(path, interfaces)| {
            path != device
                && interfaces.get(DEVICE).is_some_and(|audio| {
                    get::<bool>(audio, "Connected") && audio.get("Adapter") == props.get("Adapter")
                })
        }) {
            return false;
        }
        let Some(profile) = self
            .extensions
            .edifier
            .profile(device)
            .or_else(|| self.extensions.profile(props))
            .filter(|profile| matches!(profile.backend, Backend::Edifier(_)))
        else {
            return false;
        };
        let model_name = profile.name.to_ascii_uppercase();
        // Keep the control link only while this headphone model's audio link is active.
        objects.iter().any(|(path, interfaces)| {
            path != device
                && interfaces.get(DEVICE).is_some_and(|audio| {
                    get::<bool>(audio, "Connected")
                        && audio.get("Adapter") == props.get("Adapter")
                        && ["Name", "Alias"]
                            .iter()
                            .any(|key| get::<String>(audio, key).to_ascii_uppercase() == model_name)
                })
        })
    }

    fn reconnect_edifier(self: &Rc<Self>) {
        for (device, _) in self.devices() {
            self.connections.maintain(
                self,
                &device,
                super::connection::RetryPolicy {
                    delays: &[1, 5, 15, 60],
                    stalled_after: 30,
                    eligible: App::edifier_can_initialize,
                    needed: App::edifier_needs_connection,
                    description: "Edifier BLE reconnect",
                },
            );
        }
    }

    pub fn update_edifier(self: &Rc<Self>) {
        self.reconnect_edifier();
        if !self.enabled("Edifier") {
            for (device, props) in self.devices() {
                let uuids: Vec<String> = get(&props, "UUIDs");
                if !get::<bool>(&props, "Connected")
                    || !uuids.iter().any(|uuid| self.extensions.has_service(uuid))
                    || uuids
                        .iter()
                        .any(|uuid| matches!(short_uuid(uuid), Some(0x110b | 0x110d | 0x111e)))
                {
                    continue;
                }
                let app = self.clone();
                spawn(async move {
                    app.edifier_disconnect(&device).await;
                    Ok(())
                });
            }
        }
        let mut found = BTreeMap::new();
        if self.enabled("Edifier") {
            let objects = self.objects.borrow();
            for (service_path, interfaces) in objects.iter() {
                let Some(service) = interfaces.get(SERVICE) else {
                    continue;
                };
                let Some(device) = service
                    .get("Device")
                    .and_then(|value| value.get::<glib::variant::ObjectPath>())
                else {
                    continue;
                };
                let Some(props) = objects
                    .get(device.as_str())
                    .and_then(|interfaces| interfaces.get(DEVICE))
                else {
                    continue;
                };
                if !get::<bool>(props, "Connected") || !get::<bool>(props, "ServicesResolved") {
                    continue;
                }
                // Existing audio sessions keep their immutable profile across catalogue reloads.
                let uuid = get::<String>(service, "UUID");
                let profile = self
                    .extensions
                    .edifier
                    .profile(device.as_str())
                    .filter(|profile| profile.service(&uuid))
                    .or_else(|| self.extensions.service(&uuid));
                let Some(profile) = profile else {
                    continue;
                };
                let Backend::Edifier(model) = profile.backend else {
                    continue;
                };
                let Match::Gatt { notify, write, .. } = &profile.matching else {
                    continue;
                };
                let mut rx = None;
                let mut tx = None;
                for (path, interfaces) in objects.iter() {
                    let Some(characteristic) = interfaces.get(CHARACTERISTIC) else {
                        continue;
                    };
                    if characteristic
                        .get("Service")
                        .and_then(|value| value.get::<glib::variant::ObjectPath>())
                        .as_ref()
                        .map(|path| path.as_str())
                        != Some(service_path.as_str())
                    {
                        continue;
                    }
                    let flags: Vec<String> = get(characteristic, "Flags");
                    match get::<String>(characteristic, "UUID").as_str() {
                        uuid if uuid.eq_ignore_ascii_case(notify)
                            && flags.iter().any(|flag| flag == "notify") =>
                        {
                            rx = Some(path.clone())
                        }
                        uuid if uuid.eq_ignore_ascii_case(write)
                            && flags.iter().any(|flag| flag == "write") =>
                        {
                            tx = Some(path.clone())
                        }
                        _ => {}
                    }
                }
                if let (Some(rx), Some(tx)) = (rx, tx) {
                    found.insert(device.to_string(), (profile, model, rx, tx));
                }
            }
        }
        let owner = self.bluez_owner.borrow().clone();
        let devices = self.devices();
        let mut sessions = self.extensions.edifier.sessions.borrow_mut();
        sessions.retain(|device, headset| {
            let control_adapter = devices
                .iter()
                .find(|(path, _)| path == device)
                .and_then(|(_, props)| props.get("Adapter"));
            let audio_connected = devices.iter().any(|(path, props)| {
                path != device
                    && get::<bool>(props, "Connected")
                    && control_adapter.is_some()
                    && props.get("Adapter") == control_adapter
                    && (headset
                        .state
                        .text("address")
                        .as_ref()
                        .is_some_and(|address| {
                            get::<String>(props, "Address").eq_ignore_ascii_case(address)
                        })
                        || ["Name", "Alias"].iter().any(|key| {
                            get::<String>(props, key)
                                .eq_ignore_ascii_case(headset.state.profile.name.as_str())
                        }))
            });
            let keep = self.enabled("Edifier") && owner == headset.link.owner && audio_connected;
            let alive = keep
                && found.get(device).is_some_and(|(profile, model, rx, tx)| {
                    profile.id == headset.state.profile.id
                        && *model == headset.model
                        && *rx == headset.link.rx
                        && *tx == headset.link.tx
                });
            if !alive {
                let subscribed = headset.link.invalidate();
                if subscribed && owner == headset.link.owner {
                    let bus = self.system.clone();
                    let owner = headset.link.owner.clone();
                    let rx = headset.link.rx.clone();
                    spawn(async move {
                        let _ = call(
                            &bus,
                            &owner,
                            &rx,
                            CHARACTERISTIC,
                            "StopNotify",
                            ().to_variant(),
                        )
                        .await;
                        Ok(())
                    });
                }
            }
            if !keep {
                self.extensions
                    .edifier
                    .initialized
                    .borrow_mut()
                    .remove(device);
                self.connections.reset_maintenance(device);
            }
            keep
        });
        for (device, (profile, model, rx, tx)) in found {
            let adapter = devices
                .iter()
                .find(|(path, _)| path == &device)
                .and_then(|(_, props)| props.get("Adapter"));
            let audio_connected = devices.iter().any(|(path, props)| {
                path != &device
                    && get::<bool>(props, "Connected")
                    && adapter.is_some()
                    && props.get("Adapter") == adapter
                    && (sessions
                        .get(&device)
                        .and_then(|h| h.state.text("address").clone())
                        .is_some_and(|address| {
                            get::<String>(props, "Address").eq_ignore_ascii_case(&address)
                        })
                        || ["Name", "Alias"].iter().any(|key| {
                            get::<String>(props, key).eq_ignore_ascii_case(&profile.name)
                        }))
            });
            if !audio_connected {
                let app = self.clone();
                spawn(async move {
                    app.edifier_disconnect(&device).await;
                    Ok(())
                });
                continue;
            }
            if sessions
                .get(&device)
                .is_some_and(|headset| headset.link.alive.get())
            {
                continue;
            }
            let previous = sessions.remove(&device);
            let state = Session::new(profile);
            if let Some(previous) = &previous {
                state.copy_cache(&previous.state);
            }
            let headset = Rc::new(Headset {
                model,
                state,
                link: GattSession::new(owner.clone(), rx, tx, "Edifier"),
                refresh_queued: Cell::new(false),
                decoder: RefCell::new(Decoder::new(model)),
            });
            sessions.insert(device.clone(), headset.clone());
            if !self
                .extensions
                .edifier
                .initialized
                .borrow_mut()
                .insert(device.clone())
            {
                if !self
                    .extensions
                    .edifier
                    .transactions
                    .borrow()
                    .contains(&device)
                {
                    let app = self.clone();
                    spawn(async move {
                        app.edifier_disconnect(&device).await;
                        Ok(())
                    });
                }
                continue;
            }
            self.extensions
                .edifier
                .transactions
                .borrow_mut()
                .insert(device.clone());
            let app = self.clone();
            spawn(async move {
                if !headset.link.alive.get() {
                    app.extensions
                        .edifier
                        .transactions
                        .borrow_mut()
                        .remove(&device);
                    app.extensions
                        .edifier
                        .initialized
                        .borrow_mut()
                        .remove(&device);
                    app.reconnect_edifier();
                    app.refresh();
                    return Ok(());
                }
                let result = app.edifier_operation(&device, None).await;
                app.edifier_disconnect(&device).await;
                app.extensions
                    .edifier
                    .transactions
                    .borrow_mut()
                    .remove(&device);
                if result.is_err() {
                    app.extensions
                        .edifier
                        .initialized
                        .borrow_mut()
                        .remove(&device);
                    app.reconnect_edifier();
                } else {
                    app.connections.reset_maintenance(&device);
                }
                app.refresh();
                if headset.link.alive.get() {
                    result
                } else {
                    Ok(())
                }
            });
        }
    }

    async fn edifier_disconnect(&self, device: &str) {
        if !self.bluez_owner.borrow().is_empty()
            && self
                .properties(device, DEVICE)
                .is_some_and(|props| get::<bool>(&props, "Connected"))
        {
            if let Err(error) = self
                .connections
                .disconnect(self, device, ALL_PROFILES, 0)
                .await
            {
                crate::logging::write(4, format!("Edifier BLE disconnect: {error}"));
            }
        }
    }

    async fn edifier_connect(&self, device: &str) -> Result<()> {
        if self
            .extensions
            .edifier
            .sessions
            .borrow()
            .get(device)
            .is_some_and(|h| h.link.alive.get())
        {
            return Ok(());
        }
        let owner = self.bluez_owner.borrow().clone();
        if owner.is_empty() || !self.enabled("Edifier") {
            return Err("Edifier controls are unavailable".into());
        }
        if !self
            .properties(device, DEVICE)
            .is_some_and(|props| get::<bool>(&props, "Connected"))
        {
            self.connections
                .connect_retry(self, device, ALL_PROFILES, || {
                    self.enabled("Edifier")
                        && self
                            .extensions
                            .edifier
                            .sessions
                            .borrow()
                            .contains_key(device)
                })
                .await?;
        }
        for _ in 0..150 {
            if self
                .extensions
                .edifier
                .sessions
                .borrow()
                .get(device)
                .is_some_and(|h| h.link.alive.get())
            {
                return Ok(());
            }
            if !self.enabled("Edifier")
                || *self.bluez_owner.borrow() != owner
                || !self
                    .extensions
                    .edifier
                    .sessions
                    .borrow()
                    .contains_key(device)
            {
                return Err("Edifier controls are unavailable".into());
            }
            glib::timeout_future(Duration::from_millis(100)).await;
        }
        Err("Edifier BLE services did not become ready".into())
    }

    pub fn edifier_value(
        self: &Rc<Self>,
        path: &str,
        interface: &str,
        changed: &Properties,
    ) -> bool {
        if interface != CHARACTERISTIC {
            return false;
        }
        let Some(bytes) = changed
            .get("Value")
            .and_then(|value| value.get::<Vec<u8>>())
        else {
            return false;
        };
        let session = self
            .extensions
            .edifier
            .sessions
            .borrow()
            .iter()
            .find(|(_, headset)| headset.link.rx == path)
            .map(|(device, headset)| (device.clone(), headset.clone()));
        let Some((device, headset)) = session else {
            return false;
        };
        let frames = headset.decoder.borrow_mut().push(&bytes);
        let mut menu_changed = false;
        for (head, payload) in frames {
            if head == 0xCC {
                if let Some(&command) = payload.first() {
                    headset.state.notified(command);
                }
                if !headset.state.busy.get() && !headset.refresh_queued.replace(true) {
                    let app = self.clone();
                    let headset = headset.clone();
                    let device = device.clone();
                    spawn(async move {
                        if !headset.link.alive.get() {
                            return Ok(());
                        }
                        let result = app.edifier_operation(&device, None).await;
                        headset.refresh_queued.set(false);
                        if headset.link.alive.get() {
                            result
                        } else {
                            Ok(())
                        }
                    });
                }
                continue;
            }
            let Some(reply) = reply(headset.model, &payload) else {
                continue;
            };
            headset.state.apply(&reply_values(&reply));
            menu_changed = true;
            if let Some(&command) = payload.first() {
                headset.link.deliver(command, reply);
            }
        }
        menu_changed
    }

    async fn edifier_operation(
        self: &Rc<Self>,
        device: &str,
        change: Option<(String, Value)>,
    ) -> Result<()> {
        let headset = self
            .extensions
            .edifier
            .sessions
            .borrow()
            .get(device)
            .cloned()
            .ok_or("Edifier controls are not connected")?;
        if !headset.state.begin() {
            return Err("An Edifier command is already in progress".into());
        }
        self.refresh();
        let io = EdifierIo {
            app: self,
            device,
            headset: &headset,
        };
        let result = async {
            headset.link.subscribe(&self.system).await?;
            headset
                .state
                .queries(&io, &headset.state.profile.prepare)
                .await?;
            if let Some((control, value)) = change {
                headset.state.set(&io, &control, &value).await?;
            } else {
                headset
                    .state
                    .queries(&io, &headset.state.profile.refresh)
                    .await?;
            }
            Ok(())
        }
        .await;
        headset
            .state
            .finish(result.as_ref().err().map(ToString::to_string));
        self.refresh();
        result
    }

    pub async fn edifier_action(
        self: &Rc<Self>,
        device: &str,
        change: Option<(String, Value)>,
    ) -> Result<()> {
        if !self
            .extensions
            .edifier
            .transactions
            .borrow_mut()
            .insert(device.to_string())
        {
            return Err("An Edifier command is already in progress".into());
        }
        if change.is_none() {
            if let Some(headset) = self.extensions.edifier.sessions.borrow().get(device) {
                headset.state.manual_refresh();
            }
        }
        self.refresh();
        let (name, icon) = self
            .extensions
            .edifier
            .sessions
            .borrow()
            .get(device)
            .map(|headset| {
                (
                    headset.state.profile.name.clone(),
                    headset.state.profile.icon.clone(),
                )
            })
            .unwrap_or_else(|| {
                (
                    "Edifier headphones".into(),
                    "audio-headphones-symbolic".into(),
                )
            });
        let progress = Progress::new(&self.session, &name, &icon);
        let changing = change.is_some();
        let result = async {
            self.edifier_connect(device).await?;
            progress.stage(40);
            self.edifier_operation(device, change).await?;
            if changing {
                progress.stage(75);
                self.edifier_operation(device, None).await?;
            }
            Ok(())
        }
        .await;
        progress.stage(95);
        self.edifier_disconnect(device).await;
        self.extensions
            .edifier
            .transactions
            .borrow_mut()
            .remove(device);
        self.refresh();
        if let Err(error) = &result {
            self.report(error);
        }
        result
    }

    pub async fn edifier_power_off(self: &Rc<Self>, device: &str) -> Result<()> {
        if !self
            .extensions
            .edifier
            .transactions
            .borrow_mut()
            .insert(device.to_string())
        {
            return Err("An Edifier command is already in progress".into());
        }
        self.refresh();
        let (name, icon) = self
            .extensions
            .edifier
            .sessions
            .borrow()
            .get(device)
            .map(|headset| {
                (
                    headset.state.profile.name.clone(),
                    headset.state.profile.icon.clone(),
                )
            })
            .unwrap_or_else(|| {
                (
                    "Edifier headphones".into(),
                    "audio-headphones-symbolic".into(),
                )
            });
        let progress = Progress::new(&self.session, &name, &icon);
        if let Err(error) = self.edifier_connect(device).await {
            progress.stage(95);
            self.edifier_disconnect(device).await;
            self.extensions
                .edifier
                .transactions
                .borrow_mut()
                .remove(device);
            self.refresh();
            self.report(&error);
            return Err(error);
        }
        let headset = self
            .extensions
            .edifier
            .sessions
            .borrow()
            .get(device)
            .cloned();
        let Some(headset) = headset else {
            self.edifier_disconnect(device).await;
            self.extensions
                .edifier
                .transactions
                .borrow_mut()
                .remove(device);
            self.refresh();
            return Err("Edifier controls are not connected".into());
        };
        if headset.state.busy.replace(true) {
            self.edifier_disconnect(device).await;
            self.extensions
                .edifier
                .transactions
                .borrow_mut()
                .remove(device);
            self.refresh();
            return Err("An Edifier command is already in progress".into());
        }
        self.refresh();
        progress.stage(60);
        let result = headset
            .state
            .power_off(&EdifierIo {
                app: self,
                device,
                headset: &headset,
            })
            .await;
        headset.state.busy.set(false);
        self.refresh();
        progress.stage(95);
        self.edifier_disconnect(device).await;
        self.extensions
            .edifier
            .transactions
            .borrow_mut()
            .remove(device);
        self.refresh();
        if let Err(error) = &result {
            self.report(error);
        }
        result
    }

    pub fn edifier_ble_battery(&self, device: &str, address: &str) -> Option<u8> {
        self.extensions
            .edifier
            .sessions
            .borrow()
            .iter()
            .find(|(path, headset)| {
                path.as_str() == device
                    || headset
                        .state
                        .text("address")
                        .as_ref()
                        .is_some_and(|value| value.eq_ignore_ascii_case(address))
            })
            .and_then(|(_, headset)| {
                headset
                    .state
                    .number("battery")
                    .and_then(|value| value.try_into().ok())
            })
    }

    pub fn is_edifier_control(&self, device: &str, props: &Properties) -> bool {
        let uuids: Vec<String> = get(props, "UUIDs");
        self.extensions
            .edifier
            .sessions
            .borrow()
            .contains_key(device)
            || (uuids.iter().any(|uuid| self.extensions.has_service(uuid))
                && !uuids
                    .iter()
                    .any(|uuid| matches!(short_uuid(uuid), Some(0x110b | 0x110d | 0x111e))))
    }

    pub fn edifier_rows(&self) -> Vec<(String, Row)> {
        let devices = self.devices();
        self.extensions
            .edifier
            .sessions
            .borrow()
            .iter()
            .take(256)
            .enumerate()
            .map(|(index, (device, headset))| {
                let busy = headset.state.busy.get()
                    || self
                        .extensions
                        .edifier
                        .transactions
                        .borrow()
                        .contains(device);
                let mut parent = Row::new(
                    (55 << 8) + index as i32,
                    &headset.state.profile.name,
                    &headset.state.profile.icon,
                    Action::None,
                );
                parent.tooltip = headset.state.error.borrow().clone();
                parent.children = headset.state.rows(device, busy);
                let control_adapter = devices
                    .iter()
                    .find(|(path, _)| path == device)
                    .and_then(|(_, props)| props.get("Adapter"));
                let audio_path = headset.state.text("address").as_ref().and_then(|address| {
                    devices
                        .iter()
                        .find(|(path, props)| {
                            path != device
                                && get::<bool>(props, "Connected")
                                && control_adapter.is_some()
                                && props.get("Adapter") == control_adapter
                                && get::<String>(props, "Address").eq_ignore_ascii_case(address)
                        })
                        .map(|(path, _)| path.clone())
                });
                (audio_path.unwrap_or_else(|| device.clone()), parent)
            })
            .collect()
    }

    pub fn edifier_tooltip(&self, address: &str) -> Option<String> {
        self.extensions
            .edifier
            .sessions
            .borrow()
            .values()
            .find_map(|headset| {
                if headset.state.text("address").as_deref() != Some(address) {
                    return None;
                }
                headset.state.status()
            })
    }
}

struct EdifierIo<'a> {
    app: &'a App,
    device: &'a str,
    headset: &'a Headset,
}

impl DeviceIo for EdifierIo<'_> {
    async fn query(&self, command: u8) -> Result<Updates> {
        self.headset
            .query(&self.app.system, command)
            .await
            .map(|reply| reply_values(&reply))
    }
    async fn write(&self, bytes: &[u8]) -> Result<()> {
        self.headset.write(&self.app.system, bytes).await
    }
    async fn send(&self, bytes: &[u8]) -> Result<()> {
        self.headset.send(&self.app.system, bytes).await
    }
    fn expected_disconnect(&self) -> bool {
        !self.headset.link.alive.get()
            && *self.app.bluez_owner.borrow() == self.headset.link.owner
            && self
                .app
                .properties(self.device, DEVICE)
                .is_none_or(|props| !get::<bool>(&props, "Connected"))
    }
}

pub(super) fn reply_values(reply: &Reply) -> Updates {
    let (key, value) = match reply {
        Reply::Noise(mode, ambient) => {
            let mut values = vec![("noise".into(), Some(Value::Number((*mode).into())))];
            if let Some(ambient) = ambient {
                values.push((
                    "ambient".into(),
                    (3..=9)
                        .contains(ambient)
                        .then(|| Value::Number(i32::from(*ambient) - 6)),
                ));
            }
            return values;
        }
        Reply::Game(value) => ("game", Some(Value::Bool(*value))),
        Reply::OtherScene => ("game", None),
        Reply::Prompt(value) => ("prompt", Some(Value::Number((*value).into()))),
        Reply::Address(value) => ("address", Some(Value::Text(value.clone()))),
        Reply::Firmware(value) => ("firmware", Some(Value::Bytes(value.to_vec()))),
        Reply::Battery(value) => ("battery", Some(Value::Number((*value).into()))),
        Reply::Sleep(value) => (
            "sleep",
            Some(match value {
                Sleep::Off => Value::Number(0),
                Sleep::Minutes(value) => Value::Number((*value).into()),
                Sleep::On => Value::Active,
            }),
        ),
        Reply::Idle(value) => ("idle", Some(Value::Bool(*value))),
        Reply::Equalizer(values) => (
            "equalizer",
            Some(Value::Numbers(
                values.iter().copied().map(i32::from).collect(),
            )),
        ),
    };
    vec![(key.into(), value)]
}
