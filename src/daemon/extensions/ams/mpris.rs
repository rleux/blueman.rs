use super::*;

const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const XML: &str = r#"<node>
<interface name="org.mpris.MediaPlayer2">
 <method name="Raise"/><method name="Quit"/>
 <property name="CanQuit" type="b" access="read"/>
 <property name="CanRaise" type="b" access="read"/>
 <property name="HasTrackList" type="b" access="read"/>
 <property name="Identity" type="s" access="read"/>
 <property name="SupportedUriSchemes" type="as" access="read"/>
 <property name="SupportedMimeTypes" type="as" access="read"/>
</interface>
<interface name="org.mpris.MediaPlayer2.Player">
 <method name="Next"/><method name="Previous"/><method name="Pause"/>
 <method name="PlayPause"/><method name="Stop"/><method name="Play"/>
 <method name="Seek"><arg type="x" direction="in"/></method>
 <method name="SetPosition"><arg type="o" direction="in"/><arg type="x" direction="in"/></method>
 <method name="OpenUri"><arg type="s" direction="in"/></method>
 <signal name="Seeked"><arg type="x"/></signal>
 <property name="PlaybackStatus" type="s" access="read"/>
 <property name="LoopStatus" type="s" access="readwrite"/>
 <property name="Shuffle" type="b" access="readwrite"/>
 <property name="Rate" type="d" access="readwrite"/>
 <property name="Metadata" type="a{sv}" access="read"/>
 <property name="Volume" type="d" access="readwrite"/>
 <property name="Position" type="x" access="read"/>
 <property name="MinimumRate" type="d" access="read"/>
 <property name="MaximumRate" type="d" access="read"/>
 <property name="CanGoNext" type="b" access="read"/>
 <property name="CanGoPrevious" type="b" access="read"/>
 <property name="CanPlay" type="b" access="read"/>
 <property name="CanPause" type="b" access="read"/>
 <property name="CanSeek" type="b" access="read"/>
 <property name="CanControl" type="b" access="read"/>
</interface></node>"#;

pub(super) struct Player {
    bus: gio::DBusConnection,
    alias: String,
    properties: RefCell<Properties>,
    identity: RefCell<String>,
}

// Callbacks are dispatched on the GLib context that registered the object.
// Capture only the device and generation, so exports cannot retain old AMS sessions.
fn current(device: &str, instance: u64) -> Option<(Rc<App>, Rc<Media>)> {
    let mut found = None;
    with_app(|app| {
        let media = app.extensions.ams.sessions.borrow().get(device).cloned();
        if let Some(media) = media
            .filter(|media| media.instance == instance && media.alive.get() && media.ready.get())
        {
            found = Some((app, media));
        }
    });
    found
}

fn identity(alias: &str, media: Option<&Media>) -> String {
    let app = media
        .and_then(|m| m.metadata.borrow().get(&(0, 0)).cloned())
        .unwrap_or_default();
    if app.is_empty() {
        alias.into()
    } else {
        format!("{alias} • {app}")
    }
}

fn playback(media: Option<&Media>) -> &'static str {
    match media
        .and_then(|m| m.metadata.borrow().get(&(0, 1)).cloned())
        .as_deref()
        .and_then(|v| v.split(',').next())
    {
        Some("0") => "Paused",
        Some("1" | "2" | "3") => "Playing",
        _ => "Stopped",
    }
}

fn seconds(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn properties(media: Option<&Media>, controllable: bool) -> Properties {
    let active = media.filter(|m| m.alive.get() && m.ready.get());
    let supports = |id| active.is_some_and(|m| m.commands.borrow().contains(&id));
    let mut metadata = BTreeMap::<String, glib::Variant>::new();
    let mut volume = 1.0;
    let mut position = 0i64;
    if let Some(media) = active {
        let values = media.metadata.borrow();
        if [0, 1, 2]
            .iter()
            .any(|id| values.get(&(2, *id)).is_some_and(|s| !s.is_empty()))
        {
            let track = glib::variant::ObjectPath::try_from(format!(
                "/org/blueman_rs/track/t{}",
                media.track.get()
            ))
            .unwrap();
            metadata.insert("mpris:trackid".into(), track.to_variant());
            for (id, key) in [(2, "xesam:title"), (1, "xesam:album")] {
                if let Some(value) = values.get(&(2, id)) {
                    metadata.insert(key.into(), value.to_variant());
                }
            }
            if let Some(value) = values.get(&(2, 0)) {
                metadata.insert("xesam:artist".into(), vec![value].to_variant());
            }
        }
        let duration = values.get(&(2, 3)).and_then(|v| seconds(v));
        if !metadata.is_empty() {
            if let Some(duration) = duration {
                metadata.insert(
                    "mpris:length".into(),
                    ((duration * 1_000_000.0) as i64).to_variant(),
                );
            }
        }
        if let Some(value) = values
            .get(&(0, 2))
            .and_then(|v| seconds(v))
            .filter(|v| *v <= 1.0)
        {
            volume = value;
        }
        if let Some(info) = values.get(&(0, 1)) {
            let parts: Vec<_> = info.split(',').collect();
            if let [state, rate, elapsed] = parts.as_slice() {
                if let Some(mut elapsed) = seconds(elapsed) {
                    if *state != "0" {
                        if let (Some(at), Ok(rate)) = (media.playback_at.get(), rate.parse::<f64>())
                        {
                            if rate.is_finite() {
                                elapsed += at.elapsed().as_secs_f64() * rate;
                            }
                        }
                    }
                    elapsed = elapsed.max(0.0);
                    if let Some(duration) = duration {
                        elapsed = elapsed.min(duration);
                    }
                    position = (elapsed * 1_000_000.0) as i64;
                }
            }
        }
    }
    Properties::from([
        ("PlaybackStatus".into(), playback(active).to_variant()),
        ("Metadata".into(), metadata.to_variant()),
        ("Volume".into(), volume.to_variant()),
        ("Position".into(), position.to_variant()),
        (
            "LoopStatus".into(),
            match active.and_then(|m| adjust::mode(m, (1, 3))) {
                Some(1) => "Track",
                Some(2) => "Playlist",
                _ => "None",
            }
            .to_variant(),
        ),
        (
            "Shuffle".into(),
            active
                .and_then(|m| adjust::mode(m, (1, 2)))
                .is_some_and(|v| v != 0)
                .to_variant(),
        ),
        ("Rate".into(), 1.0f64.to_variant()),
        ("MinimumRate".into(), 1.0f64.to_variant()),
        ("MaximumRate".into(), 1.0f64.to_variant()),
        ("CanControl".into(), controllable.to_variant()),
        ("CanSeek".into(), false.to_variant()),
        ("CanPlay".into(), (supports(0) || supports(2)).to_variant()),
        ("CanPause".into(), (supports(1) || supports(2)).to_variant()),
        ("CanGoNext".into(), supports(3).to_variant()),
        ("CanGoPrevious".into(), supports(4).to_variant()),
    ])
}

fn command(media: &Media, method: &str) -> Option<Option<u8>> {
    let supports = |id| media.commands.borrow().contains(&id);
    let playing = playback(Some(media)) == "Playing";
    let selected = match method {
        "PlayPause" if supports(2) => Some(2),
        "PlayPause" if playing => Some(1),
        "PlayPause" => Some(0),
        "Play" if playing => None,
        "Pause" if !playing => None,
        "Play" if supports(0) => Some(0),
        "Pause" if supports(1) => Some(1),
        "Play" | "Pause" if supports(2) => Some(2),
        "Next" => Some(3),
        "Previous" => Some(4),
        _ => return None,
    };
    selected.is_none_or(supports).then_some(selected)
}

impl Player {
    pub async fn new(device: &str, media: &Media, alias: String) -> Result<Self> {
        let address =
            gio::dbus_address_get_for_bus_sync(gio::BusType::Session, None::<&gio::Cancellable>)?;
        // Each MPRIS player has a fixed object path, requiring a connection per phone.
        let bus = gio::DBusConnection::for_address_future(
            &address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
        )
        .await?;
        let instance = media.instance;
        let controllable = media.remote.is_some();
        let result: Result<()> = async {
            for interface in gio::DBusNodeInfo::for_xml(XML)?.interfaces() {
                let method_device = device.to_string();
                let property_device = device.to_string();
                let setter_device = device.to_string();
                let property_alias = alias.clone();
                bus.register_object(
                    PATH,
                    interface,
                    move |_, _, _, interface, method, _, invocation| {
                        if interface == ROOT && matches!(method, "Raise" | "Quit") {
                            invocation.return_value(Some(&().to_variant()));
                            return;
                        }
                        let Some((app, media)) = current(&method_device, instance) else {
                            invocation.return_dbus_error(
                                "org.freedesktop.DBus.Error.Failed",
                                "iPhone player is disconnected",
                            );
                            return;
                        };
                        if !controllable {
                            invocation.return_dbus_error(
                                "org.freedesktop.DBus.Error.NotSupported",
                                "This player is read-only",
                            );
                            return;
                        }
                        let Some(command) = command(&media, method) else {
                            invocation.return_dbus_error(
                                "org.freedesktop.DBus.Error.NotSupported",
                                "This control is not supported by the iPhone player",
                            );
                            return;
                        };
                        let device = method_device.clone();
                        glib::MainContext::default().spawn_local(async move {
                            let result = if let Some(command) = command {
                                app.ams_command(&device, Some(command)).await
                            } else {
                                Ok(())
                            };
                            match result {
                                Ok(()) => invocation.return_value(Some(&().to_variant())),
                                Err(error) => invocation.return_dbus_error(
                                    "org.freedesktop.DBus.Error.Failed",
                                    &error.to_string(),
                                ),
                            }
                        });
                    },
                    move |_, _, _, interface, name| {
                        let current = current(&property_device, instance);
                        let media = current.as_ref().map(|(_, m)| m.as_ref());
                        if interface == ROOT {
                            match name {
                                "Identity" => identity(&property_alias, media).to_variant(),
                                "SupportedUriSchemes" | "SupportedMimeTypes" => {
                                    Vec::<String>::new().to_variant()
                                }
                                _ => false.to_variant(),
                            }
                        } else {
                            properties(media, controllable)
                                .remove(name)
                                .unwrap_or_else(|| ().to_variant())
                        }
                    },
                    move |_, _, _, _, name, value| {
                        let Some((app, media)) = current(&setter_device, instance) else {
                            return false;
                        };
                        if !controllable {
                            return false;
                        }
                        if let Some(adjustment) = adjust::Adjustment::parse(name, &value) {
                            return app.adjust_ams(&setter_device, &media, adjustment);
                        }
                        let Some(value) = value.get::<f64>() else {
                            return false;
                        };
                        if name == "Rate" && value == 1.0 {
                            return true;
                        }
                        if name == "Rate" && value == 0.0 {
                            let Some(command) = command(&media, "Pause") else {
                                return false;
                            };
                            let device = setter_device.clone();
                            spawn(async move {
                                if let Some(command) = command {
                                    app.ams_command(&device, Some(command)).await?;
                                }
                                Ok(())
                            });
                            return true;
                        }
                        false
                    },
                )?;
            }
            let suffix = device.trim_start_matches("/org/bluez/").replace('/', "_");
            let name = format!("org.mpris.MediaPlayer2.blueman_rs_{suffix}");
            let reply = call(
                &bus,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "RequestName",
                (name, 4u32).to_variant(),
            )
            .await?;
            if reply.get::<(u32,)>() != Some((1,)) {
                return Err("An iPhone media player is already registered".into());
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            let _ = bus.close_future().await;
            return Err(error);
        }
        let mut initial = properties(Some(media), controllable);
        initial.remove("Position");
        Ok(Self {
            bus,
            identity: RefCell::new(identity(&alias, Some(media))),
            alias,
            properties: RefCell::new(initial),
        })
    }

    pub fn playback_changed(&self, media: &Media, value: &str) {
        if media.playback_at.get().is_none() {
            return;
        }
        let Some(elapsed) = value.split(',').nth(2).and_then(seconds) else {
            return;
        };
        let next = (elapsed * 1_000_000.0) as i64;
        let previous = properties(Some(media), media.remote.is_some())["Position"]
            .get::<i64>()
            .unwrap();
        // Allow timestamp/transport jitter; larger corrections resync client progress bars.
        if next.abs_diff(previous) > 2_000_000 {
            let _ = self
                .bus
                .emit_signal(None, PATH, PLAYER, "Seeked", Some(&(next,).to_variant()));
        }
    }

    pub fn changed(&self, media: &Media) {
        let mut properties = properties(Some(media), media.remote.is_some());
        properties.remove("Position"); // MPRIS explicitly forbids PropertiesChanged for Position.
        let changed: Properties = properties
            .iter()
            .filter(|(key, value)| self.properties.borrow().get(*key) != Some(*value))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        *self.properties.borrow_mut() = properties;
        if !changed.is_empty() {
            let _ = self.bus.emit_signal(
                None,
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                Some(&(PLAYER, changed, Vec::<String>::new()).to_variant()),
            );
        }
        let identity = identity(&self.alias, Some(media));
        if *self.identity.borrow() != identity {
            *self.identity.borrow_mut() = identity.clone();
            let _ = self.bus.emit_signal(
                None,
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                Some(
                    &(
                        ROOT,
                        Properties::from([("Identity".into(), identity.to_variant())]),
                        Vec::<String>::new(),
                    )
                        .to_variant(),
                ),
            );
        }
    }

    pub async fn close(self) {
        let _ = self.bus.close_future().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn metadata_types_position_and_play_pause_fallback() {
        let media = Media {
            instance: 1,
            owner: ":1.1".into(),
            remote: None,
            update: None,
            alive: Cell::new(true),
            busy: Cell::new(false),
            ready: Cell::new(true),
            commands: RefCell::new(vec![0, 1, 3]),
            metadata: RefCell::new(BTreeMap::from([
                ((2, 2), "Track".into()),
                ((2, 0), "Artist".into()),
                ((2, 3), "123.5".into()),
                ((0, 1), "0,1,10".into()),
            ])),
            error: RefCell::default(),
            mpris: RefCell::default(),
            track: Cell::new(7),
            playback_at: Cell::new(Some(Instant::now() - Duration::from_secs(5))),
        };
        let props = properties(Some(&media), true);
        assert_eq!(props["Position"].get::<i64>(), Some(10_000_000));
        assert_eq!(props["PlaybackStatus"].get::<String>().unwrap(), "Paused");
        let metadata = props["Metadata"].get::<Properties>().unwrap();
        assert_eq!(metadata["mpris:length"].get::<i64>(), Some(123_500_000));
        assert_eq!(
            metadata["mpris:trackid"]
                .get::<glib::variant::ObjectPath>()
                .unwrap()
                .as_str(),
            "/org/blueman_rs/track/t7"
        );
        assert_eq!(
            metadata["xesam:artist"].get::<Vec<String>>(),
            Some(vec!["Artist".into()])
        );
        assert_eq!(command(&media, "PlayPause"), Some(Some(0)));
        assert_eq!(command(&media, "Pause"), Some(None));
        assert_eq!(command(&media, "Seek"), None);
        media.metadata.borrow_mut().insert((0, 1), "1,1,10".into());
        assert_eq!(command(&media, "PlayPause"), Some(Some(1)));
        assert!(
            properties(Some(&media), true)["Position"]
                .get::<i64>()
                .unwrap()
                >= 15_000_000
        );
        assert!(seconds("NaN").is_none());
        assert!(seconds("inf").is_none());
        assert!(seconds("-1").is_none());
    }
}
