mod adjust;
mod mpris;

use super::*;

const SERVICE: &str = "org.bluez.GattService1";
const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";
const UUID: &str = "89d3502b-0f36-433a-8ef4-c502ad55f8dc";
const REMOTE: &str = "9b3c81d8-57b1-4a8a-b8df-0e56f7ca51c2";
const UPDATE: &str = "2f7cabce-808d-411f-9a0c-bb92ba96c102";
#[derive(Default)]
pub(super) struct Ams {
    sessions: RefCell<BTreeMap<String, Rc<Media>>>,
}

struct Media {
    instance: u64,
    mpris: RefCell<Option<mpris::Player>>,
    track: Cell<u64>,
    playback_at: Cell<Option<std::time::Instant>>,
    owner: String,
    remote: Option<GattSession<()>>,
    update: Option<GattSession<()>>,
    alive: Cell<bool>,
    busy: Cell<bool>,
    ready: Cell<bool>,
    commands: RefCell<Vec<u8>>,
    metadata: RefCell<BTreeMap<(u8, u8), String>>,
    error: RefCell<Option<String>>,
}

impl Media {
    fn check_alive(&self) -> Result<()> {
        if self.alive.get() {
            Ok(())
        } else {
            Err("AMS connection was closed".into())
        }
    }

    async fn stop(&self, bus: &gio::DBusConnection) {
        for link in [&self.remote, &self.update].into_iter().flatten() {
            if link.invalidate() {
                let _ = call(
                    bus,
                    &self.owner,
                    &link.rx,
                    CHARACTERISTIC,
                    "StopNotify",
                    ().to_variant(),
                )
                .await;
            }
        }
    }

    fn matches(&self, owner: &str, remote: &Option<String>, update: &Option<String>) -> bool {
        self.alive.get()
            && self.owner == owner
            && self.remote.as_ref().map(|link| &link.rx) == remote.as_ref()
            && self.update.as_ref().map(|link| &link.rx) == update.as_ref()
    }
}

// Retain only known player, queue and track attributes.
fn metadata(value: &[u8]) -> Option<((u8, u8), String)> {
    let [entity, attribute, flags, text @ ..] = value else {
        return None;
    };
    if !matches!((*entity, *attribute), (0, 0..=2) | (1, 2..=3) | (2, 0..=3)) || text.len() > 4096 {
        return None;
    }
    // A truncated packet can end halfway through a UTF-8 character.
    let mut text = String::from_utf8_lossy(text).into_owned();
    // shortcut: mark truncated text; add Entity Attribute reads when full titles are needed.
    if flags & 1 != 0 {
        text.push('…');
    }
    Some(((*entity, *attribute), text))
}

impl App {
    pub(super) fn update_ams(self: &Rc<Self>) {
        let owner = self.bluez_owner.borrow().clone();
        let mut found = BTreeMap::new();
        if self.enabled("AMS") && !owner.is_empty() {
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
                if !get::<bool>(props, "Connected") || get::<bool>(props, "Blocked") {
                    continue;
                }
                if self.ble_pairing_blocks(device.as_str(), props) {
                    continue;
                }
                let mut remote = None;
                let mut update = None;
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
                    if !["write", "notify"]
                        .iter()
                        .all(|f| flags.iter().any(|v| v == f))
                    {
                        continue;
                    }
                    let uuid = get::<String>(c, "UUID");
                    if uuid.eq_ignore_ascii_case(REMOTE) {
                        remote = Some(child.clone());
                    }
                    if uuid.eq_ignore_ascii_case(UPDATE) {
                        update = Some(child.clone());
                    }
                }
                if remote.is_some() || update.is_some() {
                    found.insert(device.to_string(), (remote, update));
                }
            }
        }
        let mut sessions = self.extensions.ams.sessions.borrow_mut();
        for (device, media) in sessions.iter() {
            if !found.get(device).is_some_and(|(r, u)| {
                media.matches(&owner, r, u)
                    && (!media.ready.get()
                        || [&media.remote, &media.update]
                            .into_iter()
                            .flatten()
                            .all(|link| self.gatt_notifying(&link.rx)))
            }) && media.alive.replace(false)
                && !media.busy.replace(true)
            {
                let app = self.clone();
                let device = device.clone();
                let media = media.clone();
                spawn(async move {
                    app.finish_ams(&device, &media).await;
                    Ok(())
                });
            }
        }
        for (device, (remote, update)) in found {
            // Retiring sessions stay here until outstanding calls and StopNotify finish.
            if sessions.contains_key(&device) {
                continue;
            }
            let link = |path: String| {
                GattSession::new(owner.clone(), path.clone(), path, "Apple Media Service")
            };
            static NEXT_INSTANCE: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1);
            let media = Rc::new(Media {
                instance: NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                mpris: RefCell::default(),
                track: Cell::new(1),
                playback_at: Cell::new(None),
                owner: owner.clone(),
                remote: remote.map(link),
                update: update.map(link),
                alive: Cell::new(true),
                busy: Cell::new(true),
                ready: Cell::new(false),
                commands: RefCell::default(),
                metadata: RefCell::default(),
                error: RefCell::default(),
            });
            sessions.insert(device.clone(), media.clone());
            let app = self.clone();
            spawn(async move {
                if let Err(e) = app.setup_ams(&device, &media).await {
                    *media.error.borrow_mut() = Some(e.to_string());
                }
                app.finish_ams(&device, &media).await;
                Ok(())
            });
        }
    }

    async fn setup_ams(self: &Rc<Self>, device: &str, media: &Media) -> Result<()> {
        media.check_alive()?;
        for link in [&media.remote, &media.update].into_iter().flatten() {
            self.subscribe_gatt(device, &media.alive, link).await?;
        }
        if let Some(update) = &media.update {
            media.check_alive()?;
            update.write(&self.system, &[0, 0, 1, 2]).await?;
            media.check_alive()?;
            update.write(&self.system, &[2, 0, 1, 2, 3]).await?;
            media.check_alive()?;
            // Queue modes are optional; older players may reject their subscription.
            let _ = update.write(&self.system, &[1, 2, 3]).await;
        }
        media.ready.set(true);
        let alias = self
            .properties(device, DEVICE)
            .map(|p| get::<String>(&p, "Alias"))
            .unwrap_or_else(|| "iPhone".into());
        let player = mpris::Player::new(device, media, alias).await?;
        if !media.alive.get() {
            player.close().await;
            return Err("AMS connection was closed".into());
        }
        *media.mpris.borrow_mut() = Some(player);
        Ok(())
    }

    async fn finish_ams(self: &Rc<Self>, device: &str, media: &Rc<Media>) {
        if !media.alive.get() {
            let player = media.mpris.borrow_mut().take();
            if let Some(player) = player {
                player.close().await;
            }
            media.stop(&self.system).await;
            self.extensions.ams.sessions.borrow_mut().remove(device);
            self.update_ams();
        } else {
            media.busy.set(false);
        }
        self.refresh();
    }

    pub(super) fn ams_value(&self, path: &str, interface: &str, changed: &Properties) -> bool {
        if interface != CHARACTERISTIC {
            return false;
        }
        let Some(value) = changed.get("Value").and_then(|v| v.get::<Vec<u8>>()) else {
            return false;
        };
        let mut menu_changed = false;
        for media in self
            .extensions
            .ams
            .sessions
            .borrow()
            .values()
            .filter(|m| m.alive.get())
        {
            if media.remote.as_ref().is_some_and(|link| link.rx == path) {
                let commands: Vec<_> = value
                    .iter()
                    .copied()
                    .filter(|id| *id < 14)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let mut previous = media.commands.borrow_mut();
                menu_changed |= (9..14).any(|id| previous.contains(&id) != commands.contains(&id));
                *previous = commands;
            } else if media.update.as_ref().is_some_and(|link| link.rx == path) {
                if let Some((key, text)) = metadata(&value) {
                    if key == (0, 1) {
                        if let Some(player) = media.mpris.borrow().as_ref() {
                            player.playback_changed(media, &text);
                        }
                        media.playback_at.set(Some(std::time::Instant::now()));
                    }
                    if key.0 == 2 && key.1 <= 2 && media.metadata.borrow().get(&key) != Some(&text)
                    {
                        media.track.set(media.track.get().wrapping_add(1));
                    }
                    let mut metadata = media.metadata.borrow_mut();
                    menu_changed |=
                        matches!(key, (0, 0) | (2, 2)) && metadata.get(&key) != Some(&text);
                    metadata.insert(key, text);
                }
            }
            if let Some(player) = media.mpris.borrow().as_ref() {
                player.changed(media);
            }
        }
        menu_changed
    }

    pub(crate) async fn ams_command(
        self: &Rc<Self>,
        device: &str,
        command: Option<u8>,
    ) -> Result<()> {
        if !self.enabled("AMS") {
            return Err("AMS is disabled".into());
        }
        let media = self.extensions.ams.sessions.borrow().get(device).cloned();
        let Some(media) = media else {
            if command.is_none() {
                return self.activate_gatt_service(device, "AMS", UUID).await;
            }
            return Err("AMS is unavailable".into());
        };
        if !media.alive.get() {
            return Err("AMS connection was closed".into());
        }
        if let Some(command) = command {
            if !media.commands.borrow().contains(&command) {
                return Err("Media command is unsupported".into());
            }
        }
        if media.busy.replace(true) {
            return Err("AMS is busy".into());
        }
        let result = match command {
            Some(command) => match &media.remote {
                Some(link) => link.write(&self.system, &[command]).await,
                None => Err("AMS remote commands are unavailable".into()),
            },
            None => {
                media.stop(&self.system).await;
                // Retry through a fresh session, after releasing all old subscriptions.
                media.alive.set(false);
                Ok(())
            }
        };
        *media.error.borrow_mut() = result.as_ref().err().map(ToString::to_string);
        self.finish_ams(device, &media).await;
        result
    }

    pub(super) fn ams_rows(&self) -> Vec<(String, Row)> {
        let mut rows: Vec<_> = self
            .extensions
            .ams
            .sessions
            .borrow()
            .iter()
            .filter(|(_, m)| m.alive.get())
            .map(|(device, media)| {
                let mut row = Row::new(0, "Apple Media Service", "multimedia-player", Action::None);
                if media.ready.get() {
                    let metadata = media.metadata.borrow();
                    for (key, label) in [((0, 0), "Player"), ((2, 2), "Title")] {
                        if let Some(text) = metadata.get(&key).filter(|s| !s.is_empty()) {
                            let mut info =
                                Row::new(0, &format!("{label}: {text}"), "", Action::None);
                            info.sensitive = false;
                            row.children.push(info);
                        }
                    }
                    for (id, label, icon) in [
                        (9, "Skip forward", "media-seek-forward"),
                        (10, "Skip backward", "media-seek-backward"),
                        (11, "Like track", "emblem-favorite"),
                        (12, "Dislike track", "thumbs-down"),
                        (13, "Bookmark track", "bookmark-new"),
                    ] {
                        if media.commands.borrow().contains(&id) {
                            let mut button =
                                Row::new(0, label, icon, Action::Ams(device.clone(), Some(id)));
                            button.sensitive = !media.busy.get();
                            row.children.push(button);
                        }
                    }
                }
                if let Some(error) = media.error.borrow().as_ref() {
                    row.tooltip = Some(error.clone());
                    let mut retry = Row::new(
                        0,
                        "Retry Apple Media Service",
                        "view-refresh-symbolic",
                        Action::Ams(device.clone(), None),
                    );
                    retry.sensitive = !media.busy.get();
                    row.children.push(retry);
                } else if row.children.is_empty() {
                    let mut info = Row::new(
                        0,
                        if media.busy.get() {
                            "Connecting Apple Media Service…"
                        } else {
                            "No active media player"
                        },
                        "",
                        Action::None,
                    );
                    info.sensitive = false;
                    row.children.push(info);
                }
                (device.clone(), row)
            })
            .collect();
        if self.enabled("AMS") {
            for (device, props) in self.devices() {
                if !get::<bool>(&props, "Connected")
                    || get::<bool>(&props, "Blocked")
                    || !get::<Vec<String>>(&props, "UUIDs")
                        .iter()
                        .any(|uuid| uuid.eq_ignore_ascii_case(UUID))
                    || self.extensions.ams.sessions.borrow().contains_key(&device)
                {
                    continue;
                }
                let mut row = Row::new(0, "Apple Media Service", "multimedia-player", Action::None);
                row.children.push(Row::new(
                    0,
                    "Activate Apple Media Service",
                    "view-refresh-symbolic",
                    Action::Ams(device.clone(), None),
                ));
                rows.push((device, row));
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_is_bounded_and_truncation_is_visible() {
        assert!(metadata(&[2, 2]).is_none());
        assert!(metadata(&[9, 0, 0, b'x']).is_none());
        assert!(metadata(
            &[2, 2, 0]
                .into_iter()
                .chain(vec![b'x'; 4097])
                .collect::<Vec<_>>()
        )
        .is_none());
        assert_eq!(
            metadata(&[2, 2, 0, b'H', b'i']),
            Some(((2, 2), "Hi".into()))
        );
        assert_eq!(
            metadata(&[2, 2, 1, b'H', 0xc3]),
            Some(((2, 2), "H�…".into()))
        );
        assert_eq!(metadata(&[2, 2, 0]), Some(((2, 2), String::new())));
    }
}
