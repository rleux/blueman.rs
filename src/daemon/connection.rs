use super::*;
use futures_channel::oneshot;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

type Completion = std::result::Result<(), String>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Operation {
    Connect(String),
    Disconnect(String, i16),
}

struct Pending {
    operation: Operation,
    waiters: RefCell<Vec<oneshot::Sender<Completion>>>,
    start: RefCell<Option<oneshot::Sender<()>>>,
}

// Link state comes from BlueZ; pending describes our connecting/disconnecting state.
#[derive(Default)]
struct DeviceConnection {
    pending: Option<Rc<Pending>>,
    queued: VecDeque<Rc<Pending>>,
    retries: BTreeMap<String, Retry>,
    maintenance: Option<Rc<Maintenance>>,
}

struct Retry {
    failures: usize,
    next: Instant,
    last_attempt: Option<Instant>,
    pending: bool,
    generation: Rc<()>,
}

impl Retry {
    fn new(now: Instant, interval: Duration) -> Self {
        Self {
            failures: 0,
            next: now + interval,
            last_attempt: None,
            pending: false,
            generation: Rc::new(()),
        }
    }

    fn failed(&mut self, now: Instant, interval: Duration) {
        let multiplier = [1, 2, 5, 15][self.failures.min(3)];
        self.failures = (self.failures + 1).min(4);
        self.pending = false;
        self.last_attempt = Some(now);
        self.next = now + interval * multiplier;
    }

    fn seen(&mut self, now: Instant) {
        // Advertisement bursts must not turn a failed connection into a busy loop.
        if self
            .last_attempt
            .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(30))
        {
            self.next = now;
        }
    }
}

#[derive(Default)]
struct Maintenance {
    attempts: Cell<usize>,
    running: Cell<bool>,
    cancel: RefCell<Option<oneshot::Sender<()>>>,
}

impl Drop for Maintenance {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.get_mut().take() {
            let _ = cancel.send(());
        }
    }
}

// Dropping a cancelled operation must release queued callers too.
struct Attempt {
    device: Rc<RefCell<DeviceConnection>>,
    pending: Rc<Pending>,
}

impl Attempt {
    fn finish(&self, result: Completion) {
        for waiter in self.pending.waiters.borrow_mut().drain(..) {
            let _ = waiter.send(result.clone());
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.finish(Err("Bluetooth connection operation cancelled".into()));
        let active = self
            .device
            .borrow()
            .pending
            .as_ref()
            .is_some_and(|pending| Rc::ptr_eq(pending, &self.pending));
        if !active {
            self.device
                .borrow_mut()
                .queued
                .retain(|pending| !Rc::ptr_eq(pending, &self.pending));
            return;
        }
        self.device.borrow_mut().pending.take();
        loop {
            let next = self.device.borrow_mut().queued.pop_front();
            let Some(next) = next else {
                break;
            };
            let start = next.start.borrow_mut().take();
            if start.is_some_and(|start| start.send(()).is_ok()) {
                self.device.borrow_mut().pending = Some(next);
                break;
            }
            for waiter in next.waiters.borrow_mut().drain(..) {
                let _ = waiter.send(Err("Bluetooth connection operation cancelled".into()));
            }
        }
    }
}

async fn wait_for_retry(delay: u32, cancelled: &mut oneshot::Receiver<()>) -> bool {
    futures_lite::future::race(
        async {
            glib::timeout_future_seconds(delay).await;
            true
        },
        async {
            let _ = cancelled.await;
            false
        },
    )
    .await
}

pub struct RetryPolicy {
    pub delays: &'static [u32],
    pub stalled_after: u32,
    pub eligible: fn(&App, &str) -> bool,
    pub needed: fn(&App, &str) -> bool,
    pub description: &'static str,
}

#[derive(Default)]
pub struct Connections {
    devices: RefCell<BTreeMap<String, Rc<RefCell<DeviceConnection>>>>,
    timer: RefCell<Option<glib::SourceId>>,
    interval: Cell<u32>,
}

impl Connections {
    fn device(&self, path: &str) -> Rc<RefCell<DeviceConnection>> {
        self.devices
            .borrow_mut()
            .entry(path.into())
            .or_default()
            .clone()
    }

    fn current(&self, path: &str, device: &Rc<RefCell<DeviceConnection>>) -> bool {
        self.devices
            .borrow()
            .get(path)
            .is_some_and(|current| Rc::ptr_eq(current, device))
    }

    pub fn forget(&self, path: &str) {
        let device = self.devices.borrow_mut().remove(path);
        if let Some(device) = device {
            Self::cancel(&device);
        }
    }

    pub fn forget_adapter(&self, path: &str) {
        let prefix = format!("{path}/");
        let paths: Vec<_> = self
            .devices
            .borrow()
            .keys()
            .filter(|path| path.starts_with(&prefix))
            .cloned()
            .collect();
        for path in paths {
            self.forget(&path);
        }
    }

    fn cancel(device: &RefCell<DeviceConnection>) {
        let (task, queued, pending) = {
            let mut device = device.borrow_mut();
            (
                device.maintenance.take(),
                std::mem::take(&mut device.queued),
                device.pending.clone(),
            )
        };
        if let Some(task) = task {
            if let Some(cancel) = task.cancel.borrow_mut().take() {
                let _ = cancel.send(());
            }
        }
        for pending in queued {
            pending.start.borrow_mut().take();
            for waiter in pending.waiters.borrow_mut().drain(..) {
                let _ = waiter.send(Err("Bluetooth device is unavailable".into()));
            }
        }
        if let Some(pending) = pending {
            for waiter in pending.waiters.borrow_mut().drain(..) {
                let _ = waiter.send(Err("Bluetooth device is unavailable".into()));
            }
        }
    }

    pub fn clear(&self) {
        let devices = std::mem::take(&mut *self.devices.borrow_mut());
        for device in devices.into_values() {
            Self::cancel(&device);
        }
    }

    async fn run(&self, app: &App, path: &str, operation: Operation) -> Result<()> {
        let owner = app.bluez_owner.borrow().clone();
        if owner.is_empty() {
            return Err("Bluetooth service is unavailable".into());
        }
        let device = self.device(path);
        let (active, previous) = {
            let device = device.borrow();
            (
                device.pending.is_some(),
                device.queued.back().or(device.pending.as_ref()).cloned(),
            )
        };
        if let Some(previous) = previous.filter(|pending| pending.operation == operation) {
            let (sender, receiver) = oneshot::channel();
            previous.waiters.borrow_mut().push(sender);
            return receiver
                .await
                .map_err(|_| "Bluetooth operation stopped")?
                .map_err(Into::into);
        }
        let pending = Rc::new(Pending {
            operation: operation.clone(),
            waiters: RefCell::new(vec![]),
            start: RefCell::new(None),
        });
        let attempt = Attempt {
            device: device.clone(),
            pending: pending.clone(),
        };
        if active {
            let (sender, receiver) = oneshot::channel();
            *pending.start.borrow_mut() = Some(sender);
            device.borrow_mut().queued.push_back(pending.clone());
            receiver
                .await
                .map_err(|_| "Bluetooth device is unavailable")?;
        } else {
            device.borrow_mut().pending = Some(pending.clone());
        }
        if *app.bluez_owner.borrow() != owner || !self.current(path, &attempt.device) {
            return Err("Bluetooth device is unavailable".into());
        }
        let mut result = self.dispatch(app, &owner, path, &operation).await;
        if *app.bluez_owner.borrow() != owner || !self.current(path, &attempt.device) {
            result = Err("Bluetooth device is unavailable".into());
        }
        attempt.finish(result.as_ref().map(|_| ()).map_err(ToString::to_string));
        drop(attempt);
        with_app(|app| app.connections.arm_autoconnect(&app));
        result
    }

    pub async fn connect(&self, app: &App, path: &str, uuid: &str) -> Result<()> {
        let uuid = uuid.to_ascii_lowercase();
        if uuid != ALL_PROFILES && short_uuid(&uuid).is_none() {
            return Err("unsupported service UUID".into());
        }
        self.run(app, path, Operation::Connect(uuid)).await
    }

    pub async fn connect_retry(
        &self,
        app: &App,
        path: &str,
        uuid: &str,
        eligible: impl Fn() -> bool,
    ) -> Result<()> {
        let owner = app.bluez_owner.borrow().clone();
        if let Err(error) = self.connect(app, path, uuid).await {
            if !error.to_string().contains("org.bluez.Error.Failed")
                || !eligible()
                || *app.bluez_owner.borrow() != owner
            {
                return Err(error);
            }
            glib::timeout_future_seconds(1).await;
            if !eligible() || *app.bluez_owner.borrow() != owner || !app.powered() {
                return Err("Bluetooth connection is no longer required".into());
            }
            if !app
                .properties(path, DEVICE)
                .is_some_and(|props| get::<bool>(&props, "Connected"))
            {
                self.connect(app, path, uuid).await?;
            }
        }
        Ok(())
    }

    pub async fn disconnect(&self, app: &App, path: &str, uuid: &str, port: i16) -> Result<()> {
        let uuid = uuid.to_ascii_lowercase();
        if uuid != ALL_PROFILES && short_uuid(&uuid).is_none() {
            return Err("unsupported service UUID".into());
        }
        let marked = app
            .properties(path, DEVICE)
            .is_some_and(|props| app.mark_proximity_disconnect(path, &props));
        let result = self.run(app, path, Operation::Disconnect(uuid, port)).await;
        if marked {
            if result.is_ok() {
                app.finish_proximity_disconnect(path);
            } else {
                app.forget_proximity_disconnect(path);
            }
        }
        result
    }

    pub fn autoconnect_enabled(&self, app: &App, props: &Properties) -> bool {
        let target = get::<String>(props, "Address");
        app.config("autoconnect")
            .value("services", Vec::<(String, String)>::new())
            .iter()
            .any(|(device, uuid)| {
                address(device).is_some_and(|a| a.eq_ignore_ascii_case(&target))
                    && uuid.eq_ignore_ascii_case(ALL_PROFILES)
            })
    }

    pub fn set_autoconnect(&self, app: &Rc<App>, path: &str, enabled: bool) -> Result<()> {
        if !app.enabled("AutoConnect") {
            return Err("Auto-connect plugin is disabled".into());
        }
        let props = app
            .properties(path, DEVICE)
            .ok_or("Bluetooth device is unavailable")?;
        if !get::<bool>(&props, "Paired") {
            return Err("Pair this device first".into());
        }
        if enabled && is_iphone(&props) && !get::<bool>(&props, "Trusted") {
            return Err("Trust the iPhone first to enable automatic connections".into());
        }
        let target = get::<String>(&props, "Address");
        let mut services = app
            .config("autoconnect")
            .value("services", Vec::<(String, String)>::new());
        services.retain(|(device, uuid)| {
            !(address(device).is_some_and(|a| a.eq_ignore_ascii_case(&target))
                && uuid.eq_ignore_ascii_case(ALL_PROFILES))
        });
        // Use the path format expected by the original Blueman settings window.
        if enabled {
            services.push((path.into(), ALL_PROFILES.into()));
        }
        app.config("autoconnect")
            .set("services", &services.to_variant())?;
        app.update_autoconnect();
        app.refresh();
        Ok(())
    }

    pub fn update_autoconnect(&self, app: &Rc<App>) {
        let services = app
            .config("autoconnect")
            .value("services", Vec::<(String, String)>::new());
        if !app.enabled("AutoConnect")
            || !app.powered()
            || app.bluez_owner.borrow().is_empty()
            || services.is_empty()
        {
            if let Some(timer) = self.timer.borrow_mut().take() {
                timer.remove();
            }
            for device in self.devices.borrow().values() {
                device.borrow_mut().retries.clear();
            }
            return;
        }
        let interval = app
            .config("autoconnect")
            .value("interval", 60_i32)
            .clamp(30, 1800) as u32;
        let changed = self.interval.replace(interval) != interval;
        let now = Instant::now();
        let targets: Vec<_> = services
            .into_iter()
            .filter_map(|(address, uuid)| {
                app.find_device(&address)
                    .map(|(path, _)| (path, uuid.to_ascii_lowercase()))
            })
            .collect();
        for (path, device) in self.devices.borrow().iter() {
            device.borrow_mut().retries.retain(|uuid, _| {
                targets
                    .iter()
                    .any(|(target, service)| target == path && service == uuid)
            });
        }
        for (path, uuid) in targets {
            let device = self.device(&path);
            let mut device = device.borrow_mut();
            let retry = device
                .retries
                .entry(uuid)
                .or_insert_with(|| Retry::new(now, Duration::from_secs(interval.into())));
            if changed {
                *retry = Retry::new(now, Duration::from_secs(interval.into()));
            }
        }
        self.arm_autoconnect(app);
    }

    fn arm_autoconnect(&self, app: &Rc<App>) {
        if let Some(timer) = self.timer.borrow_mut().take() {
            timer.remove();
        }
        if !app.enabled("AutoConnect") || !app.powered() || app.bluez_owner.borrow().is_empty() {
            return;
        }
        let next = self
            .devices
            .borrow()
            .iter()
            .filter_map(|(path, device)| {
                let props = app.properties(path, DEVICE)?;
                if get::<bool>(&props, "Connected")
                    || is_iphone(&props)
                    || get::<bool>(&props, "Blocked")
                    || !app.autoconnect_allowed(path, &props)
                {
                    return None;
                }
                let device = device.borrow();
                if device.pending.is_some() {
                    return None;
                }
                device
                    .retries
                    .values()
                    .filter(|retry| !retry.pending)
                    .map(|retry| retry.next)
                    .min()
            })
            .min();
        let Some(next) = next else {
            return;
        };
        let delay = next
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        *self.timer.borrow_mut() = Some(glib::timeout_add_local_once(delay, || {
            with_app(|app| {
                app.connections.timer.borrow_mut().take();
                app.connections.autoconnect(&app);
                app.connections.arm_autoconnect(&app);
            });
        }));
    }

    fn autoconnect(&self, app: &Rc<App>) {
        if !app.enabled("AutoConnect") || !app.powered() || app.bluez_owner.borrow().is_empty() {
            return;
        }
        let services = app
            .config("autoconnect")
            .value("services", Vec::<(String, String)>::new());
        for (address, uuid) in services {
            let Some((path, props)) = app.find_device(&address) else {
                continue;
            };
            if get::<bool>(&props, "Connected")
                || is_iphone(&props)
                || get::<bool>(&props, "Blocked")
                || !app.autoconnect_allowed(&path, &props)
            {
                continue;
            }
            let uuid = uuid.to_ascii_lowercase();
            let device = self.device(&path);
            let generation = {
                let mut device = device.borrow_mut();
                if device.pending.is_some() {
                    continue;
                }
                let Some(retry) = device.retries.get_mut(&uuid) else {
                    continue;
                };
                if retry.pending || retry.next > Instant::now() {
                    continue;
                }
                // Reserve the retry before spawning so a sighting cannot schedule it twice.
                retry.pending = true;
                retry.last_attempt = Some(Instant::now());
                retry.generation.clone()
            };
            let app = app.clone();
            spawn(async move {
                let owner = app.bluez_owner.borrow().clone();
                if !app.enabled("AutoConnect")
                    || !app.powered()
                    || !app.connections.current(&path, &device)
                    || !device.borrow().retries.get(&uuid).is_some_and(|retry| {
                        retry.pending && Rc::ptr_eq(&retry.generation, &generation)
                    })
                {
                    return Ok(());
                }
                let result = async {
                    app.connections
                        .remember_connection(&app, &path, &props, &uuid)?;
                    app.connections.connect(&app, &path, &uuid).await
                }
                .await;
                if *app.bluez_owner.borrow() != owner || !app.connections.current(&path, &device) {
                    return Ok(());
                }
                if let Some(retry) = device
                    .borrow_mut()
                    .retries
                    .get_mut(&uuid)
                    .filter(|retry| Rc::ptr_eq(&retry.generation, &generation))
                {
                    let interval = Duration::from_secs(app.connections.interval.get().into());
                    if result.is_ok() {
                        *retry = Retry::new(Instant::now(), interval);
                    } else {
                        retry.failed(Instant::now(), interval);
                    }
                }
                app.connections.arm_autoconnect(&app);
                if result.is_ok()
                    && app.enabled("AutoConnect")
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
    }

    pub fn observed(&self, app: &Rc<App>, path: &str, changed: &Properties) {
        let Some(device) = self.devices.borrow().get(path).cloned() else {
            return;
        };
        let now = Instant::now();
        if changed.get("Connected").and_then(|v| v.get::<bool>()) == Some(true) {
            for retry in device.borrow_mut().retries.values_mut() {
                *retry = Retry::new(now, Duration::from_secs(self.interval.get().into()));
            }
        }
        if (changed.contains_key("RSSI")
            || changed.contains_key("ManufacturerData")
            || changed.contains_key("ServiceData"))
            && !app.properties(path, DEVICE).is_some_and(|p| is_iphone(&p))
        {
            for retry in device.borrow_mut().retries.values_mut() {
                retry.seen(now);
            }
            self.autoconnect(app);
        }
        self.arm_autoconnect(app);
    }

    pub fn reset_maintenance(&self, path: &str) {
        if let Some(device) = self.devices.borrow().get(path) {
            if let Some(task) = device.borrow().maintenance.as_ref() {
                task.attempts.set(0);
            }
        }
    }

    pub fn maintain(&self, app: &Rc<App>, path: &str, policy: RetryPolicy) {
        if !(policy.eligible)(app, path) {
            let Some(device) = self.devices.borrow().get(path).cloned() else {
                return;
            };
            let task = device.borrow_mut().maintenance.take();
            if let Some(task) = task {
                if let Some(cancel) = task.cancel.borrow_mut().take() {
                    let _ = cancel.send(());
                }
            }
            return;
        }
        let device = self.device(path);
        let task = device
            .borrow_mut()
            .maintenance
            .get_or_insert_with(|| Rc::new(Maintenance::default()))
            .clone();
        if !(policy.needed)(app, path) || task.running.replace(true) {
            return;
        }
        let (cancel, mut cancelled) = oneshot::channel();
        *task.cancel.borrow_mut() = Some(cancel);
        let app = app.clone();
        let path = path.to_string();
        let owner = app.bluez_owner.borrow().clone();
        spawn(async move {
            loop {
                let delay = policy.delays[task.attempts.get().min(policy.delays.len() - 1)];
                if !wait_for_retry(delay, &mut cancelled).await {
                    break;
                }
                if *app.bluez_owner.borrow() != owner
                    || !app.connections.current(&path, &device)
                    || !(policy.eligible)(&app, &path)
                    || !(policy.needed)(&app, &path)
                {
                    break;
                }
                if app
                    .properties(&path, DEVICE)
                    .is_some_and(|props| get::<bool>(&props, "Connected"))
                {
                    if !wait_for_retry(policy.stalled_after, &mut cancelled).await {
                        break;
                    }
                    if *app.bluez_owner.borrow() != owner
                        || !(policy.eligible)(&app, &path)
                        || !(policy.needed)(&app, &path)
                    {
                        break;
                    }
                    let _ = app
                        .connections
                        .disconnect(&app, &path, ALL_PROFILES, 0)
                        .await;
                } else if let Err(error) = app.connections.connect(&app, &path, ALL_PROFILES).await
                {
                    crate::logging::write(4, format!("{}: {error}", policy.description));
                }
                task.attempts
                    .set((task.attempts.get() + 1).min(policy.delays.len() - 1));
                if !(policy.needed)(&app, &path) {
                    break;
                }
            }
            task.running.set(false);
            task.cancel.borrow_mut().take();
            Ok(())
        });
    }

    async fn dispatch(
        &self,
        app: &App,
        owner: &str,
        path: &str,
        operation: &Operation,
    ) -> Result<()> {
        let device = app
            .properties(path, DEVICE)
            .ok_or("unknown Bluetooth device")?;
        if matches!(operation, Operation::Connect(_)) && app.ble_pairing_blocks(path, &device) {
            return Err("Wait for BLE pairing to finish".into());
        }
        match operation {
            Operation::Connect(uuid) => match short_uuid(uuid) {
                Some(0x1115..=0x1117) if app.enabled("NMPANSupport") => {
                    app.nm_connect(&device, false).await?
                }
                Some(0x1103) if app.enabled("NMDUNSupport") => {
                    app.nm_connect(&device, true).await?
                }
                Some(0x1101) if app.enabled("SerialManager") => {
                    app.serial_connect(path, &device, uuid).await?
                }
                Some(0x1115..=0x1117) => {
                    call(
                        &app.system,
                        owner,
                        path,
                        "org.bluez.Network1",
                        "Connect",
                        (&uuid,).to_variant(),
                    )
                    .await?;
                }
                _ if uuid == ALL_PROFILES => {
                    call(&app.system, owner, path, DEVICE, "Connect", ().to_variant()).await?;
                }
                _ => {
                    call(
                        &app.system,
                        owner,
                        path,
                        DEVICE,
                        "ConnectProfile",
                        (&uuid,).to_variant(),
                    )
                    .await?;
                }
            },
            Operation::Disconnect(uuid, port) => {
                let port = *port;
                match short_uuid(uuid) {
                    Some(0x1115..=0x1117) if app.enabled("NMPANSupport") => {
                        app.nm_disconnect(&device).await?
                    }
                    Some(0x1103) if app.enabled("NMDUNSupport") => {
                        app.nm_disconnect(&device).await?
                    }
                    Some(0x1101) if app.enabled("SerialManager") => {
                        app.serial_disconnect(port).await?
                    }
                    Some(0x1115..=0x1117) => {
                        call(
                            &app.system,
                            owner,
                            path,
                            "org.bluez.Network1",
                            "Disconnect",
                            ().to_variant(),
                        )
                        .await?;
                    }
                    _ if uuid == ALL_PROFILES => {
                        call(
                            &app.system,
                            owner,
                            path,
                            DEVICE,
                            "Disconnect",
                            ().to_variant(),
                        )
                        .await?;
                    }
                    _ if short_uuid(uuid).is_some() => {
                        call(
                            &app.system,
                            owner,
                            path,
                            DEVICE,
                            "DisconnectProfile",
                            (uuid,).to_variant(),
                        )
                        .await?;
                    }
                    _ => return Err("unsupported service UUID".into()),
                }
            }
        }
        Ok(())
    }
}

impl Connections {
    pub async fn connect_service(&self, app: &Rc<App>, path: &str, uuid: &str) -> Result<()> {
        let uuid = uuid.to_ascii_lowercase();
        if uuid != ALL_PROFILES && short_uuid(&uuid).is_none() {
            return Err("unsupported service UUID".into());
        }
        let device = app
            .properties(path, DEVICE)
            .ok_or("unknown Bluetooth device")?;
        self.remember_connection(app, path, &device, &uuid)?;
        if let Some(retry) = self.device(path).borrow_mut().retries.get_mut(&uuid) {
            *retry = Retry::new(
                Instant::now(),
                Duration::from_secs(self.interval.get().into()),
            );
        }
        self.connect(app, path, &uuid).await
    }

    fn remember_connection(
        &self,
        app: &Rc<App>,
        path: &str,
        device: &Properties,
        uuid: &str,
    ) -> Result<()> {
        if !app.enabled("RecentConns") {
            return Ok(());
        }
        let adapter_path = device
            .get("Adapter")
            .and_then(|value| value.get::<glib::variant::ObjectPath>())
            .ok_or("device has no adapter")?;
        let adapter = app
            .properties(adapter_path.as_str(), ADAPTER)
            .ok_or("device adapter is unavailable")?;
        let mut recent = app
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
        app.config("recent")
            .set("recent-connections", &recent.to_variant())?;
        app.refresh();
        Ok(())
    }
}

impl App {
    pub async fn connect_service(self: &Rc<Self>, path: &str, uuid: &str) -> Result<()> {
        self.connections.connect_service(self, path, uuid).await
    }

    pub async fn disconnect_service(
        self: &Rc<Self>,
        path: &str,
        uuid: &str,
        port: i16,
    ) -> Result<()> {
        self.connections.disconnect(self, path, uuid, port).await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_and_fresh_sightings() {
        let now = Instant::now();
        let interval = Duration::from_secs(60);
        let mut retry = Retry::new(now, interval);
        assert_eq!(retry.next, now + interval);
        for seconds in [60, 120, 300, 900, 900] {
            retry.failed(now, interval);
            assert_eq!(retry.next, now + Duration::from_secs(seconds));
        }
        retry.seen(now + Duration::from_secs(29));
        assert_eq!(retry.next, now + Duration::from_secs(900));
        retry.seen(now + Duration::from_secs(30));
        assert_eq!(retry.next, now + Duration::from_secs(30));
        assert_eq!(Retry::new(now, interval).failures, 0);
    }

    fn pending(operation: Operation) -> Rc<Pending> {
        Rc::new(Pending {
            operation,
            waiters: RefCell::new(vec![]),
            start: RefCell::new(None),
        })
    }

    #[test]
    fn cancellation_releases_queue_without_reordering() {
        let device = Rc::new(RefCell::new(DeviceConnection::default()));
        let first = pending(Operation::Connect(ALL_PROFILES.into()));
        device.borrow_mut().pending = Some(first.clone());
        let second = pending(Operation::Disconnect(ALL_PROFILES.into(), 0));
        let third = pending(Operation::Connect(
            "0000110b-0000-1000-8000-00805f9b34fb".into(),
        ));
        let (start, started) = oneshot::channel();
        *third.start.borrow_mut() = Some(start);
        device
            .borrow_mut()
            .queued
            .extend([second.clone(), third.clone()]);
        let cancelled = Attempt {
            device: device.clone(),
            pending: second,
        };
        drop(cancelled);
        assert_eq!(device.borrow().queued.len(), 1);
        assert!(Rc::ptr_eq(
            device.borrow().pending.as_ref().unwrap(),
            &first
        ));
        drop(Attempt {
            device: device.clone(),
            pending: first,
        });
        assert!(futures_lite::future::block_on(started).is_ok());
        assert!(Rc::ptr_eq(
            device.borrow().pending.as_ref().unwrap(),
            &third
        ));
        drop(Attempt {
            device: device.clone(),
            pending: third,
        });
        assert!(device.borrow().pending.is_none());
    }

    #[test]
    fn removal_invalidates_old_attempts_and_wakes_waiters() {
        let connections = Connections::default();
        let path = "/org/bluez/hci0/dev_01_23_45_67_89_AB";
        let device = connections.device(path);
        let operation = pending(Operation::Connect(ALL_PROFILES.into()));
        let (sender, receiver) = oneshot::channel();
        operation.waiters.borrow_mut().push(sender);
        device.borrow_mut().pending = Some(operation);
        connections.forget_adapter("/org/bluez/hci0");
        assert!(!connections.current(path, &device));
        assert!(futures_lite::future::block_on(receiver).unwrap().is_err());
        let replacement = connections.device(path);
        assert!(connections.current(path, &replacement));
        assert!(!Rc::ptr_eq(&device, &replacement));
    }
}
