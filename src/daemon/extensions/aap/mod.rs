mod protocol;
mod socket;

use super::*;
use protocol::Event;
use socket::{timeout, Socket};
use std::time::Duration;

pub(super) const UUID: &str = "74ec2172-0bad-4d01-8f77-997b2be0722a";
const PARTS: &[(&str, &str)] = &[
    ("headset", "Headset"),
    ("left", "Left"),
    ("right", "Right"),
    ("case", "Case"),
];

#[derive(Default)]
pub(super) struct Aap {
    sessions: RefCell<BTreeMap<String, Rc<Headset>>>,
}
impl Aap {
    pub fn profile(&self, device: &str) -> Option<Rc<Profile>> {
        Some(self.sessions.borrow().get(device)?.state().profile.clone())
    }
}

struct Pending {
    keys: Vec<String>,
    sender: futures_channel::oneshot::Sender<Updates>,
}

struct Headset {
    state: RefCell<Rc<Session>>,
    owner: String,
    address: String,
    local: String,
    alive: Cell<bool>,
    ready: Cell<bool>,
    socket: RefCell<Option<Rc<Socket>>>,
    pending: RefCell<Option<Pending>>,
}
impl Headset {
    fn state(&self) -> Rc<Session> {
        self.state.borrow().clone()
    }
    fn stop(&self) {
        self.alive.set(false);
        self.close();
    }
    fn close(&self) {
        self.ready.set(false);
        self.pending.borrow_mut().take();
        if let Some(socket) = self.socket.borrow_mut().take() {
            socket.close();
        }
        let state = self.state();
        state.update("noise", None);
        state.update("details", None);
        for (key, _) in PARTS {
            state.update(&format!("battery-{key}"), None);
        }
    }
    fn link(&self) -> Result<Rc<Socket>> {
        if !self.alive.get() {
            return Err("AirPods session was retired".into());
        }
        self.socket
            .borrow()
            .clone()
            .ok_or_else(|| "AirPods controls are disconnected".into())
    }
}

impl DeviceIo for Headset {
    async fn query(&self, _: u8) -> Result<Updates> {
        Err("AirPods use pushed state".into())
    }
    async fn write(&self, bytes: &[u8]) -> Result<()> {
        timeout(self.link()?.send(bytes), Duration::from_secs(3)).await
    }
    async fn send(&self, bytes: &[u8]) -> Result<()> {
        self.write(bytes).await
    }
    fn expected_disconnect(&self) -> bool {
        !self.alive.get()
    }
    fn notification_based(&self) -> bool {
        true
    }
    async fn write_notified(
        &self,
        bytes: &[u8],
        keys: &[String],
        duration: Duration,
    ) -> Result<Updates> {
        let (sender, receiver) = futures_channel::oneshot::channel();
        if self.pending.borrow().is_some() {
            return Err("AirPods command is busy".into());
        }
        // Install before sending: only a subsequent notification can confirm the write.
        *self.pending.borrow_mut() = Some(Pending {
            keys: keys.to_vec(),
            sender,
        });
        let result = timeout(
            async {
                self.write(bytes).await?;
                Ok(receiver.await?)
            },
            duration,
        )
        .await;
        self.pending.borrow_mut().take();
        result
    }
}

impl App {
    pub fn stop_aap(&self) {
        for headset in self.extensions.aap.sessions.borrow_mut().values() {
            headset.stop();
        }
        self.extensions.aap.sessions.borrow_mut().clear();
    }

    pub(super) fn update_aap(self: &Rc<Self>) {
        let owner = self.bluez_owner.borrow().clone();
        let mut found = BTreeMap::new();
        if !owner.is_empty() {
            for (device, props) in self.devices() {
                if !get::<bool>(&props, "Connected") || get::<bool>(&props, "Blocked") {
                    continue;
                }
                let adapter = props
                    .get("Adapter")
                    .and_then(|v| v.get::<glib::variant::ObjectPath>());
                let Some(adapter) = adapter.and_then(|p| self.properties(p.as_str(), ADAPTER))
                else {
                    continue;
                };
                if !get::<bool>(&adapter, "Powered") {
                    continue;
                }
                let profile = self.extensions.aap.profile(&device).or_else(|| {
                    let entry = self.extensions.profile_entry(&props)?;
                    if !matches!(entry.matching, MatchKey::Sdp { .. })
                        || !self.enabled(&entry.plugin)
                    {
                        return None;
                    }
                    self.extensions.profile(&props)
                });
                let Some(profile) =
                    profile.filter(|p| p.backend == Backend::Aap && self.enabled(&p.plugin))
                else {
                    continue;
                };
                found.insert(
                    device,
                    (
                        get::<String>(&props, "Address"),
                        get::<String>(&adapter, "Address"),
                        profile,
                    ),
                );
            }
        }
        let mut sessions = self.extensions.aap.sessions.borrow_mut();
        sessions.retain(|device, headset| {
            let keep = found.get(device).is_some_and(|(address, local, _)| {
                headset.owner == owner && headset.address == *address && headset.local == *local
            });
            if !keep {
                headset.stop();
            }
            keep
        });
        for (device, (address, local, profile)) in found {
            if sessions.contains_key(&device) {
                continue;
            }
            let state = Rc::new(Session::new(profile));
            state.begin();
            let headset = Rc::new(Headset {
                state: RefCell::new(state),
                owner: owner.clone(),
                address,
                local,
                alive: Cell::new(true),
                ready: Cell::new(false),
                socket: RefCell::default(),
                pending: RefCell::default(),
            });
            sessions.insert(device.clone(), headset.clone());
            let app = self.clone();
            spawn(async move {
                let result = app.run_aap(&device, &headset).await;
                if headset.alive.get() {
                    headset.close();
                    headset.state().finish(result.err().map(|e| e.to_string()));
                    app.refresh();
                }
                Ok(())
            });
        }
    }

    fn aap_event(&self, device: &str, headset: &Headset, event: Event) {
        if !headset.alive.get() {
            return;
        }
        if let Event::State(updates) = event {
            headset.state().apply(&updates);
            self.aap_model(device, headset);
            let state = headset.state();
            let mut details = vec![];
            if let Some(model) = state.text("model") {
                details.push((format!("Model: {model}"), String::new()));
            }
            for (part, label) in PARTS {
                if let Some(level) = state.number(&format!("battery-{part}")) {
                    let charging = state.text(&format!("charging-{part}")).unwrap_or_default();
                    details.push((format!("{label}: {level}%"), charging));
                }
            }
            state.update(
                "details",
                (!details.is_empty()).then_some(Value::Rows(details)),
            );
            let confirms = headset.pending.borrow().as_ref().is_some_and(|p| {
                p.keys
                    .iter()
                    .all(|key| updates.iter().any(|(k, _)| k == key))
            });
            if confirms {
                if let Some(pending) = headset.pending.borrow_mut().take() {
                    let _ = pending.sender.send(updates);
                }
            }
        }
    }

    fn aap_model(&self, device: &str, headset: &Headset) {
        if !headset.alive.get() {
            return;
        }
        let old = headset.state();
        if old.busy.get() && headset.ready.get() {
            return;
        }
        let Some(model) = old.text("model") else {
            return;
        };
        let Some(mut props) = self.properties(device, DEVICE) else {
            return;
        };
        props.insert("AapModel".into(), model.to_variant());
        if let Some(profile) = self.extensions.profile(&props).filter(|p| {
            p.backend == Backend::Aap && p.id != old.profile.id && self.enabled(&p.plugin)
        }) {
            let new = Session::new(profile);
            new.copy_cache(&old);
            new.busy.set(old.busy.get());
            *new.error.borrow_mut() = old.error.borrow().clone();
            *headset.state.borrow_mut() = Rc::new(new);
        }
    }

    async fn run_aap(self: &Rc<Self>, device: &str, headset: &Headset) -> Result<()> {
        if !headset.alive.get() {
            return Ok(());
        }
        let socket = Rc::new(Socket::open(&headset.local, &headset.address)?);
        *headset.socket.borrow_mut() = Some(socket.clone());
        initialize(&socket, |event| self.aap_event(device, headset, event)).await?;
        headset.ready.set(true);
        headset.state().finish(None);
        self.aap_model(device, headset);
        self.refresh();
        let mut retry = Some(std::time::Instant::now() + Duration::from_secs(2));
        loop {
            let packet = if let Some(deadline) = retry {
                let packet =
                    futures_lite::future::race(async { socket.receive().await.map(Some) }, async {
                        glib::timeout_future(
                            deadline.saturating_duration_since(std::time::Instant::now()),
                        )
                        .await;
                        Ok(None)
                    })
                    .await?;
                if packet.is_none() {
                    retry = None;
                    if PARTS.iter().all(|(part, _)| {
                        headset.state().number(&format!("battery-{part}")).is_none()
                    }) {
                        timeout(socket.send(protocol::NOTIFICATIONS), Duration::from_secs(3))
                            .await?;
                    }
                    continue;
                }
                packet.unwrap()
            } else {
                socket.receive().await?
            };
            if !headset.alive.get() {
                return Ok(());
            }
            if let Some(event) = protocol::parse(&packet) {
                self.aap_event(device, headset, event);
                self.refresh();
            }
        }
    }

    pub(super) async fn aap_command(self: &Rc<Self>, device: &str, command: Command) -> Result<()> {
        let headset = self
            .extensions
            .aap
            .sessions
            .borrow()
            .get(device)
            .cloned()
            .ok_or("AirPods session is unavailable")?;
        let state = headset.state();
        if !self.enabled(&state.profile.plugin) || !headset.alive.get() {
            return Err("AirPods controls are disabled".into());
        }
        if !state.begin() {
            return Err("AirPods controls are busy".into());
        }
        if matches!(command, Command::Refresh) {
            headset.stop();
            self.extensions.aap.sessions.borrow_mut().remove(device);
            self.update_aap();
            self.refresh();
            return Ok(());
        }
        self.refresh();
        let result = if !headset.ready.get() {
            Err("AirPods controls are disconnected".into())
        } else {
            match command {
                Command::Set(control, value) => state.set(headset.as_ref(), &control, &value).await,
                _ => Err("Unsupported AirPods command".into()),
            }
        };
        state.finish(result.as_ref().err().map(ToString::to_string));
        self.aap_model(device, &headset);
        self.refresh();
        result
    }

    pub(super) fn aap_battery(&self, device: &str) -> Option<u8> {
        let headset = self.extensions.aap.sessions.borrow().get(device)?.clone();
        if !headset.ready.get() {
            return None;
        }
        // Case charge must not lower the active headphone's battery indicator.
        ["headset", "left", "right"]
            .iter()
            .filter_map(|part| headset.state().number(&format!("battery-{part}")))
            .min()
            .and_then(|n| n.try_into().ok())
    }

    pub(super) fn aap_rows(&self) -> Vec<(String, Row)> {
        self.extensions
            .aap
            .sessions
            .borrow()
            .iter()
            .map(|(device, headset)| {
                let state = headset.state();
                let mut row = Row::new(0, &state.profile.name, &state.profile.icon, Action::None);
                row.children = state.rows(device, state.busy.get());
                row.tooltip = state.error.borrow().clone();
                (device.clone(), row)
            })
            .collect()
    }
}

async fn ack(socket: &Socket, features: bool, event: &mut impl FnMut(Event)) -> Result<()> {
    loop {
        if let Some(packet) = protocol::parse(&socket.receive().await?) {
            if matches!(
                (&packet, features),
                (Event::Handshake, false) | (Event::Features, true)
            ) {
                return Ok(());
            }
            event(packet);
        }
    }
}

async fn initialize(socket: &Socket, mut event: impl FnMut(Event)) -> Result<()> {
    timeout(socket.connected(), Duration::from_secs(5)).await?;
    timeout(socket.send(protocol::HANDSHAKE), Duration::from_secs(3)).await?;
    timeout(ack(socket, false, &mut event), Duration::from_secs(3)).await?;
    timeout(socket.send(protocol::FEATURES), Duration::from_secs(3)).await?;
    // The feature ACK is only documented on Pro 2; older models must not stall setup.
    futures_lite::future::race(ack(socket, true, &mut event), async {
        glib::timeout_future(Duration::from_millis(750)).await;
        Ok(())
    })
    .await?;
    timeout(socket.send(protocol::NOTIFICATIONS), Duration::from_secs(3)).await
}

#[cfg(test)]
mod tests;
