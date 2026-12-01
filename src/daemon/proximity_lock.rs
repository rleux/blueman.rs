//! Optional workstation lock based on a bonded iPhone's connection.
use super::*;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const SAVER: &str = "org.xfce.ScreenSaver";
const SAVER_PATH: &str = "/org/xfce/ScreenSaver";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const SETTLE: Duration = Duration::from_secs(2);
const BEARERS: [&str; 2] = ["org.bluez.Bearer.LE1", "org.bluez.Bearer.BREDR1"];
const RADIO_SETTLE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct ProximityLock {
    phones: RefCell<BTreeSet<String>>,
    manual: RefCell<BTreeMap<String, Instant>>,
    reasons: RefCell<BTreeMap<String, (Instant, bool)>>,
    owned: RefCell<Option<OwnedLock>>,
    revision: Cell<u64>,
    sleeping: Cell<bool>,
    settle_until: Cell<Option<Instant>>,
}

struct OwnedLock {
    phone: String,
    session: String,
    saver: String,
    revision: u64,
    confirm_by: Option<Instant>,
}

fn config_path() -> PathBuf {
    glib::user_config_dir().join("blueman-rs/lock-phones")
}

fn phone_address(props: &Properties) -> String {
    get::<String>(props, "Address").to_ascii_uppercase()
}

impl ProximityLock {
    pub(super) fn load() -> Self {
        let phones = match std::fs::read_to_string(config_path()) {
            Ok(config) => config.lines().map(str::to_owned).collect(),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    crate::logging::write(4, format!("Reading iPhone lock settings: {error}"));
                }
                BTreeSet::new()
            }
        };
        Self {
            phones: RefCell::new(phones),
            ..Default::default()
        }
    }

    fn advance(&self) -> u64 {
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        revision
    }

    pub(super) fn radio_changed(&self) {
        self.advance();
        self.manual.borrow_mut().clear();
        self.reasons.borrow_mut().clear();
        self.owned.borrow_mut().take();
        self.settle_until.set(Some(Instant::now() + RADIO_SETTLE));
    }

    pub(super) fn sleep_changed(&self, sleeping: bool) {
        self.sleeping.set(sleeping);
        self.radio_changed();
    }

    pub(super) fn enabled(&self, props: &Properties) -> bool {
        self.phones.borrow().contains(&phone_address(props))
    }
}

impl App {
    pub(super) fn proximity_lock_eligible(&self, path: &str, props: &Properties) -> bool {
        self.enabled("AutoConnect")
            && is_iphone(props)
            && get::<bool>(props, "Bonded")
            && get::<bool>(props, "Trusted")
            && !get::<bool>(props, "Blocked")
            && self.autoconnect_allowed(path, props)
            && self.connections.autoconnect_enabled(self, props)
    }

    pub(super) fn set_proximity_lock(self: &Rc<Self>, path: &str, enabled: bool) -> Result<()> {
        let props = self
            .properties(path, DEVICE)
            .ok_or("Bluetooth device is unavailable")?;
        if enabled && !self.proximity_lock_eligible(path, &props) {
            return Err("Bond and trust the iPhone, then enable Auto-connect first".into());
        }
        let address = phone_address(&props);
        if address.is_empty() {
            return Err("Bluetooth device has no address".into());
        }
        let mut phones = self.proximity_lock.phones.borrow_mut();
        let mut updated = phones.clone();
        if enabled {
            updated.insert(address.clone());
        } else {
            updated.remove(&address);
        }
        let path = config_path();
        std::fs::create_dir_all(path.parent().expect("lock settings directory"))?;
        let content = updated
            .iter()
            .map(|phone| format!("{phone}\n"))
            .collect::<String>();
        glib::file_set_contents(path, content.as_bytes())?;
        *phones = updated;
        drop(phones);
        self.proximity_lock.advance();
        if !enabled
            && self
                .proximity_lock
                .owned
                .borrow()
                .as_ref()
                .is_some_and(|lock| lock.phone == address)
        {
            self.proximity_lock.owned.borrow_mut().take();
        }
        self.refresh();
        Ok(())
    }

    pub(super) fn mark_proximity_disconnect(&self, path: &str, props: &Properties) -> bool {
        if self.proximity_lock.enabled(props) && get::<bool>(props, "Connected") {
            self.proximity_lock
                .manual
                .borrow_mut()
                .insert(path.to_owned(), Instant::now() + Duration::from_secs(35));
            true
        } else {
            false
        }
    }

    pub(super) fn finish_proximity_disconnect(&self, path: &str) {
        if let Some(deadline) = self.proximity_lock.manual.borrow_mut().get_mut(path) {
            *deadline = Instant::now() + SETTLE;
        }
    }

    pub(super) fn forget_proximity_disconnect(&self, path: &str) {
        self.proximity_lock.manual.borrow_mut().remove(path);
    }

    pub(super) fn forget_proximity_device(&self, path: &str) {
        self.forget_proximity_disconnect(path);
        self.proximity_lock.reasons.borrow_mut().remove(path);
    }

    fn proximity_bearers_down(&self, path: &str) -> bool {
        BEARERS.iter().all(|bearer| {
            self.properties(path, bearer).is_none_or(|props| {
                props.get("Connected").and_then(|v| v.get::<bool>()) == Some(false)
            })
        })
    }

    async fn proximity_drop_can_lock(&self, path: &str) -> Result<bool> {
        if let Some((seen, timeout)) = self.proximity_lock.reasons.borrow_mut().remove(path) {
            if seen.elapsed() <= RADIO_SETTLE {
                return Ok(timeout);
            }
        }

        // Fall back only when BlueZ confirms that it lacks the reason signal.
        let owner = self.bluez_owner.borrow().clone();
        let (xml,) = call(
            &self.system,
            &owner,
            path,
            "org.freedesktop.DBus.Introspectable",
            "Introspect",
            ().to_variant(),
        )
        .await?
        .get::<(String,)>()
        .ok_or("Invalid BlueZ device introspection reply")?;
        let node = gio::DBusNodeInfo::for_xml(&xml)?;
        Ok(node
            .lookup_interface(DEVICE)
            .is_some_and(|device| device.lookup_signal("Disconnected").is_none()))
    }

    pub(super) fn watch_proximity_lock(&self) {
        self.system.signal_subscribe(
            Some("org.bluez"),
            Some(DEVICE),
            Some("Disconnected"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            |_, sender, path, _, _, args| {
                let Some((reason, _)) = args.get::<(String, String)>() else {
                    return;
                };
                with_app(|app| {
                    if *app.bluez_owner.borrow() == sender
                        && app.properties(path, DEVICE).is_some_and(|props| {
                            app.proximity_lock.enabled(&props)
                                && app.proximity_lock_eligible(path, &props)
                        })
                    {
                        // Device1 emits the reason for the last bearer to go down.
                        app.proximity_lock.reasons.borrow_mut().insert(
                            path.to_owned(),
                            (Instant::now(), reason == "org.bluez.Reason.Timeout"),
                        );
                    }
                });
            },
        );
        self.session.signal_subscribe(
            Some(SAVER),
            Some(SAVER),
            Some("ActiveChanged"),
            Some(SAVER_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            |_, sender, _, _, _, args| {
                let Some((active,)) = args.get::<(bool,)>() else {
                    return;
                };
                with_app(|app| {
                    let mut owned = app.proximity_lock.owned.borrow_mut();
                    let Some(lock) = owned.as_mut().filter(|lock| lock.saver == sender) else {
                        return;
                    };
                    if !active || lock.confirm_by.is_some_and(|until| Instant::now() > until) {
                        owned.take();
                    } else {
                        lock.confirm_by = None;
                    }
                });
            },
        );
        self.system.signal_subscribe(
            Some(LOGIN),
            Some(PROPERTIES),
            Some("PropertiesChanged"),
            None,
            Some(SESSION),
            gio::DBusSignalFlags::NONE,
            |_, _, path, _, _, args| {
                let Some((_, changed, _)) = args.get::<(String, Properties, Vec<String>)>() else {
                    return;
                };
                if changed.get("Active").and_then(|v| v.get::<bool>()) == Some(false) {
                    with_app(|app| {
                        let mut owned = app.proximity_lock.owned.borrow_mut();
                        if owned.as_ref().is_some_and(|lock| lock.session == path) {
                            owned.take();
                        }
                    });
                }
            },
        );
    }

    pub(super) fn proximity_connection(self: &Rc<Self>, path: &str, connected: bool) {
        let state = &self.proximity_lock;
        if connected {
            state.reasons.borrow_mut().remove(path);
        }
        let manual = state
            .manual
            .borrow_mut()
            .remove(path)
            .is_some_and(|until| until > Instant::now());
        let Some(props) = self.properties(path, DEVICE) else {
            return;
        };
        if !state.enabled(&props) || !self.proximity_lock_eligible(path, &props) {
            return;
        }
        let address = phone_address(&props);
        {
            let mut owned = state.owned.borrow_mut();
            if owned
                .as_ref()
                .and_then(|lock| lock.confirm_by)
                .is_some_and(|until| Instant::now() > until)
            {
                owned.take();
            }
            if owned.as_ref().is_some_and(|lock| lock.phone != address) {
                return;
            }
        }
        let revision = state.advance();
        if (connected && state.owned.borrow().is_none()) || (!connected && manual) {
            return;
        }
        let Some(adapter) = props
            .get("Adapter")
            .and_then(|v| v.get::<glib::variant::ObjectPath>())
        else {
            return;
        };
        let current = move |app: &App, path: &str, address: &str| {
            let state = &app.proximity_lock;
            state.revision.get() == revision
                && !state.sleeping.get()
                && !state
                    .settle_until
                    .get()
                    .is_some_and(|until| until > Instant::now())
                && !app.pending_power.get()
                && !app.bluez_owner.borrow().is_empty()
                && app
                    .properties(adapter.as_str(), ADAPTER)
                    .is_some_and(|p| get::<bool>(&p, "Powered"))
                && app.properties(path, DEVICE).is_some_and(|p| {
                    phone_address(&p) == address
                        && state.enabled(&p)
                        && app.proximity_lock_eligible(path, &p)
                        && get::<bool>(&p, "Connected") == connected
                })
                && if connected {
                    state
                        .owned
                        .borrow()
                        .as_ref()
                        .is_some_and(|lock| lock.phone == address)
                } else {
                    state.owned.borrow().is_none()
                        && !app.devices().iter().any(|(path, props)| {
                            get::<bool>(props, "Connected")
                                && state.enabled(props)
                                && app.proximity_lock_eligible(path, props)
                        })
                }
        };
        if !current(self, path, &address) {
            return;
        }
        let app = self.clone();
        let path = path.to_owned();
        spawn(async move {
            // Give radio-off and transient reconnect signals time to settle.
            glib::timeout_future(SETTLE).await;
            if !current(&app, &path, &address) {
                return Ok(());
            }
            if !connected
                && (!app.proximity_bearers_down(&path)
                    || !app.proximity_drop_can_lock(&path).await?
                    || !current(&app, &path, &address))
            {
                return Ok(());
            }
            let session = call(
                &app.system,
                LOGIN,
                LOGIN_PATH,
                MANAGER,
                "GetSessionByPID",
                (std::process::id(),).to_variant(),
            )
            .await?
            .get::<(glib::variant::ObjectPath,)>()
            .ok_or("logind did not identify the applet session")?
            .0;
            let props = call(
                &app.system,
                LOGIN,
                session.as_str(),
                PROPERTIES,
                "GetAll",
                (SESSION,).to_variant(),
            )
            .await?
            .get::<(Properties,)>()
            .ok_or("Invalid logind session properties")?
            .0;
            if !get::<bool>(&props, "Active")
                || props.get("Remote").and_then(|v| v.get::<bool>()) != Some(false)
            {
                return Ok(());
            }
            let (saver,) = call(
                &app.session,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                (SAVER,).to_variant(),
            )
            .await?
            .get::<(String,)>()
            .ok_or("Cannot identify the XFCE screensaver")?;
            let (active,) = call(
                &app.session,
                &saver,
                SAVER_PATH,
                SAVER,
                "GetActive",
                ().to_variant(),
            )
            .await?
            .get::<(bool,)>()
            .ok_or("Cannot read XFCE screensaver state")?;
            let sleep = call(
                &app.system,
                LOGIN,
                LOGIN_PATH,
                PROPERTIES,
                "Get",
                (MANAGER, "PreparingForSleep").to_variant(),
            )
            .await?;
            if sleep
                .get::<(glib::Variant,)>()
                .and_then(|(v,)| v.get::<bool>())
                != Some(false)
                || !current(&app, &path, &address)
                || (!connected && !app.proximity_bearers_down(&path))
            {
                return Ok(());
            }
            let state = &app.proximity_lock;
            if connected {
                let lock = state.owned.borrow_mut().take();
                if !active
                    || lock.is_none_or(|lock| {
                        lock.confirm_by.is_some()
                            || lock.session != session.as_str()
                            || lock.saver != saver
                    })
                {
                    return Ok(());
                }
            } else if !active && !get::<bool>(&props, "LockedHint") {
                // XFCE uses Active for both blanking and locking. Do not claim an
                // existing active screen, but still ask logind to lock it.
                *state.owned.borrow_mut() = Some(OwnedLock {
                    phone: address,
                    session: session.to_string(),
                    saver,
                    revision,
                    confirm_by: Some(Instant::now() + SETTLE),
                });
            }
            if let Err(error) = call(
                &app.system,
                LOGIN,
                session.as_str(),
                SESSION,
                if connected { "Unlock" } else { "Lock" },
                ().to_variant(),
            )
            .await
            {
                if !connected
                    && state
                        .owned
                        .borrow()
                        .as_ref()
                        .is_some_and(|lock| lock.revision == revision)
                {
                    state.owned.borrow_mut().take();
                }
                return Err(error);
            }
            Ok(())
        });
    }
}
