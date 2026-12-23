mod discovery;
mod wire;

use super::{classic_bluetooth, *};
use classic_bluetooth::{trusted_bond, Peer};
use gtk::gdk;
use std::{io, os::fd::AsRawFd, os::fd::OwnedFd, time::Duration};
use wire::{Kind, Offer};

const PNG: &str = "image/png";
const RECEIVED: &str = "application/x-blueman-rs-received-clipboard";
const ALLOW_SESSION: gtk::ResponseType = gtk::ResponseType::Other(1);
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Default)]
pub(super) struct Sharing {
    clipboard: RefCell<Option<gtk::Clipboard>>,
    watches_changes: Cell<bool>,
    generation: Cell<u64>,
    owner: RefCell<String>,
    listeners: RefCell<BTreeMap<String, Listener>>,
    profile: RefCell<Option<gio::RegistrationId>>,
    discoveries: RefCell<BTreeMap<String, discovery::Discovery>>,
    auto: RefCell<BTreeSet<String>>,
    auto_tasks: RefCell<BTreeMap<String, glib::JoinHandle<()>>>,
    receive_allowed: RefCell<BTreeSet<String>>,
    receiving: Cell<bool>,
    sending: RefCell<BTreeSet<String>>,
}

struct Listener {
    address: String,
    source: Option<glib::Source>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(source) = self.source.take() {
            source.destroy();
        }
    }
}

struct Payload {
    offer: Offer,
    bytes: Vec<u8>,
}

impl Payload {
    fn new(kind: Kind, bytes: Vec<u8>) -> Result<Self> {
        if bytes.is_empty() || bytes.len() > wire::MAX_BYTES {
            return Err("The clipboard must contain between 1 byte and 8 MiB".into());
        }
        Ok(Self {
            offer: Offer {
                kind,
                size: bytes.len(),
            },
            bytes,
        })
    }

    fn set_clipboards(self, clipboard: &gtk::Clipboard) -> Result<()> {
        let marker = gtk::TargetEntry::new(RECEIVED, gtk::TargetFlags::empty(), 1);
        let target = |name| gtk::TargetEntry::new(name, gtk::TargetFlags::empty(), 0);
        match self.offer.kind {
            Kind::Text => {
                let text = String::from_utf8(self.bytes)?;
                if text.contains('\0') {
                    return Err("Clipboard text contains a NUL byte".into());
                }
                let text = Rc::new(text);
                set_selections(
                    clipboard,
                    &[
                        target("UTF8_STRING"),
                        target("text/plain;charset=utf-8"),
                        marker,
                    ],
                    move |_, selection, info| {
                        if info == 1 {
                            selection.set(&selection.target(), 8, &[1]);
                        } else {
                            selection.set_text(&text);
                        }
                    },
                )
            }
            Kind::Png => {
                if !self.bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                    return Err("Clipboard image has an invalid PNG signature".into());
                }
                // Retain the encoded PNG. Receiving a clipboard does not decode image data.
                let image = Rc::new(self.bytes);
                set_selections(
                    clipboard,
                    &[target(PNG), marker],
                    move |_, selection, info| {
                        let bytes = if info == 1 {
                            &[1][..]
                        } else {
                            image.as_slice()
                        };
                        selection.set(&selection.target(), 8, bytes);
                    },
                )
            }
        }
    }
}

fn set_selections(
    clipboard: &gtk::Clipboard,
    targets: &[gtk::TargetEntry],
    provide: impl Fn(&gtk::Clipboard, &gtk::SelectionData, u32) + Clone + 'static,
) -> Result<()> {
    if !clipboard.set_with_data(targets, provide.clone()) {
        return Err("Could not set the desktop clipboard".into());
    }
    // PRIMARY is optional on the desktop. Both selections advertise the same
    // received-content marker so a clipboard manager can copy it with the data.
    if let Some(display) = clipboard.display() {
        gtk::Clipboard::for_display(&display, &gdk::SELECTION_PRIMARY)
            .set_with_data(targets, provide);
    }
    Ok(())
}

struct Prompt(gtk::MessageDialog);

impl Prompt {
    fn new(title: &str, question: &str, details: &str, button: &str) -> Self {
        let dialog = gtk::MessageDialog::builder()
            .title(title)
            .text(question)
            .secondary_text(details)
            .message_type(gtk::MessageType::Question)
            .build();
        dialog.add_buttons(&[
            ("_Cancel", gtk::ResponseType::Cancel),
            (button, gtk::ResponseType::Accept),
        ]);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        Self(dialog)
    }

    async fn response(&self) -> io::Result<gtk::ResponseType> {
        self.0.present();
        wire::timeout(CONFIRM_TIMEOUT, async { Ok(self.0.run_future().await) }).await
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        dismiss(&self.0);
    }
}

impl App {
    pub(super) fn watch_clipboard(&self) {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let Some(clipboard) = gtk::Clipboard::default(&display) else {
            return;
        };
        self.clipboard
            .watches_changes
            .set(display.supports_selection_notification());
        clipboard.connect_local("owner-change", false, |_| {
            with_app(|app| app.clipboard_changed());
            None
        });
        *self.clipboard.clipboard.borrow_mut() = Some(clipboard);
    }

    pub(super) fn stop_clipboard(&self) {
        for (_, task) in std::mem::take(&mut *self.clipboard.auto_tasks.borrow_mut()) {
            task.abort();
        }
        self.clipboard.listeners.borrow_mut().clear();
        self.clipboard.discoveries.borrow_mut().clear();
        if let Some(profile) = self.clipboard.profile.borrow_mut().take() {
            let _ = self.system.unregister_object(profile);
        }
    }

    pub(super) fn update_clipboard(self: &Rc<Self>) {
        if self.clipboard.clipboard.borrow().is_none() {
            return;
        }
        let owner = self.bluez_owner.borrow().clone();
        if *self.clipboard.owner.borrow() != owner {
            self.stop_clipboard();
            self.clipboard.auto.borrow_mut().clear();
            self.clipboard.receive_allowed.borrow_mut().clear();
            *self.clipboard.owner.borrow_mut() = owner.clone();
        }
        if owner.is_empty() {
            return;
        }
        let still_trusted = |path: &String| {
            self.properties(path, DEVICE)
                .is_some_and(|props| trusted_bond(&props))
        };
        self.clipboard.auto.borrow_mut().retain(still_trusted);
        self.clipboard
            .receive_allowed
            .borrow_mut()
            .retain(still_trusted);
        self.clipboard.auto_tasks.borrow_mut().retain(|path, task| {
            let keep = self.clipboard.auto.borrow().contains(path)
                && self
                    .properties(path, DEVICE)
                    .is_some_and(|p| trusted_bond(&p) && self.clipboard_supported(path, &p));
            if !keep {
                task.abort();
            }
            keep
        });

        let adapters: BTreeMap<_, _> = self
            .adapters()
            .into_iter()
            .filter(|(_, props)| get::<bool>(props, "Powered"))
            .filter_map(|(path, props)| Some((path, address(&get::<String>(&props, "Address"))?)))
            .collect();
        let mut listeners = self.clipboard.listeners.borrow_mut();
        listeners.retain(|path, listener| {
            adapters.get(path) == Some(&listener.address)
                && listener
                    .source
                    .as_ref()
                    .is_none_or(|source| !source.is_destroyed())
        });
        for (path, address) in adapters {
            if listeners.contains_key(&path) {
                continue;
            }
            let source = match classic_bluetooth::listen(&address, wire::PSM) {
                Ok(fd) => {
                    let adapter = path.clone();
                    let owner = owner.clone();
                    let source = glib::source::unix_fd_source_new(
                        fd.as_raw_fd(),
                        glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
                        None,
                        glib::Priority::DEFAULT,
                        move |_, condition| {
                            if condition.intersects(glib::IOCondition::HUP | glib::IOCondition::ERR)
                            {
                                return glib::ControlFlow::Break;
                            }
                            if let Ok((socket, peer)) = classic_bluetooth::accept(&fd) {
                                with_app(|app| {
                                    app.accept_clipboard(
                                        peer.device_path(&adapter),
                                        adapter.clone(),
                                        &owner,
                                        socket,
                                    );
                                });
                            }
                            glib::ControlFlow::Continue
                        },
                    );
                    source.attach(None);
                    Some(source)
                }
                Err(error) => {
                    crate::logging::write(6, format!("Clipboard listener on {path}: {error}"));
                    None
                }
            };
            listeners.insert(path, Listener { address, source });
        }
        if self.clipboard.profile.borrow().is_none()
            && listeners.values().any(|listener| listener.source.is_some())
        {
            match discovery::register(self, owner) {
                Ok(profile) => *self.clipboard.profile.borrow_mut() = Some(profile),
                Err(error) => {
                    crate::logging::write(4, format!("Clipboard SDP advertisement: {error}"));
                }
            }
        }
        drop(listeners);
        self.update_clipboard_discovery();
    }

    pub(super) fn clipboard_rows(&self, path: &str, props: &Properties) -> Vec<Row> {
        if self.clipboard.clipboard.borrow().is_none()
            || !trusted_bond(props)
            || !self.clipboard_supported(path, props)
        {
            return Vec::new();
        }
        let mut share = Row::new(
            0,
            "Share clipboard",
            "edit-paste-symbolic",
            Action::ShareClipboard(path.into()),
        );
        share.tooltip =
            Some("Send text or a PNG image over Bluetooth to another blueman.rs applet.".into());
        let mut rows = vec![share];
        if self.clipboard.watches_changes.get() {
            let enabled = self.clipboard.auto.borrow().contains(path);
            let mut auto = Row::new(
                0,
                "Auto share clipboard",
                "",
                Action::AutoShareClipboard(path.into(), !enabled),
            );
            auto.toggle_type = Some("checkmark");
            auto.toggle_state = Some(enabled);
            auto.tooltip = Some("Send new clipboard contents to this device while connected, until this applet closes.".into());
            rows.push(auto);
        }
        rows
    }

    pub(super) fn set_auto_clipboard(self: &Rc<Self>, path: &str, enabled: bool) -> Result<()> {
        if enabled {
            if !self.clipboard.watches_changes.get()
                || !self.properties(path, DEVICE).is_some_and(|props| {
                    trusted_bond(&props)
                        && get::<bool>(&props, "Connected")
                        && self.clipboard_supported(path, &props)
                })
            {
                return Err("Automatic clipboard sharing requires a trusted, connected peer and clipboard change notifications".into());
            }
            self.clipboard.auto.borrow_mut().insert(path.into());
        } else {
            self.clipboard.auto.borrow_mut().remove(path);
            if let Some(task) = self.clipboard.auto_tasks.borrow_mut().remove(path) {
                task.abort();
            }
        }
        self.refresh();
        Ok(())
    }

    fn clipboard_changed(self: &Rc<Self>) {
        let generation = self.clipboard.generation.get().wrapping_add(1);
        self.clipboard.generation.set(generation);
        for (_, task) in std::mem::take(&mut *self.clipboard.auto_tasks.borrow_mut()) {
            task.abort();
        }
        for path in self.clipboard.auto.borrow().iter() {
            if !self.properties(path, DEVICE).is_some_and(|p| {
                trusted_bond(&p)
                    && get::<bool>(&p, "Connected")
                    && self.clipboard_supported(path, &p)
            }) {
                continue;
            }
            let app = self.clone();
            let peer = path.clone();
            let task = glib::MainContext::default().spawn_local(async move {
                glib::timeout_future(Duration::from_millis(300)).await;
                if let Err(error) = app.share_clipboard(&peer, Some(generation)).await {
                    crate::logging::write(6, format!("Automatic clipboard transfer: {error}"));
                }
                app.clipboard.auto_tasks.borrow_mut().remove(&peer);
            });
            self.clipboard
                .auto_tasks
                .borrow_mut()
                .insert(path.clone(), task);
        }
    }

    async fn read_clipboard(&self, automatic: bool) -> Result<Option<Payload>> {
        let clipboard = self
            .clipboard
            .clipboard
            .borrow()
            .clone()
            .ok_or("Desktop clipboard is unavailable")?;
        let (send, receive) = futures_channel::oneshot::channel();
        clipboard.request_contents(&gdk::Atom::intern("TARGETS"), move |_, selection| {
            let _ = send.send(selection.targets().unwrap_or_default());
        });
        let targets = receive.await?;
        if automatic && targets.contains(&gdk::Atom::intern(RECEIVED)) {
            return Ok(None);
        }

        let png = gdk::Atom::intern(PNG);
        if targets.contains(&png) {
            let (send, receive) = futures_channel::oneshot::channel();
            clipboard.request_contents(&png, move |_, selection| {
                let data = match selection.length() {
                    length if length > 0 && length as usize <= wire::MAX_BYTES => {
                        Ok(selection.data())
                    }
                    _ => Err("The clipboard PNG must contain between 1 byte and 8 MiB"),
                };
                let _ = send.send(data);
            });
            return Ok(Some(Payload::new(Kind::Png, receive.await??)?));
        }
        let (send, receive) = futures_channel::oneshot::channel();
        clipboard.request_text(move |_, text| {
            let text = match text {
                Some(text) if text.len() > wire::MAX_BYTES => Err("Clipboard text exceeds 8 MiB"),
                Some(text) if !text.is_empty() => Ok(Some(text.as_bytes().to_vec())),
                _ => Ok(None),
            };
            let _ = send.send(text);
        });
        receive
            .await??
            .map(|text| Payload::new(Kind::Text, text))
            .transpose()
    }

    fn clipboard_peer(&self, path: &str) -> Option<Peer> {
        let device = self.properties(path, DEVICE)?;
        if !trusted_bond(&device) {
            return None;
        }
        let remote = address(&get::<String>(&device, "Address"))?;
        let adapter_path = device.get("Adapter")?.get::<glib::variant::ObjectPath>()?;
        let adapter = self.properties(adapter_path.as_str(), ADAPTER)?;
        if !get::<bool>(&adapter, "Powered") {
            return None;
        }
        let local = address(&get::<String>(&adapter, "Address"))?;
        // Use the existing Classic ACL when BlueZ lacks optional or current
        // bearer details. The connected socket must still pass BT_SECURITY.
        let reported =
            self.trusted_classic(path, &device) && get::<u8>(&device, "SecurityLevel") >= 3;
        if !reported
            && !bluetooth_link::classic_authenticated(adapter_path.as_str(), &remote)
                .unwrap_or(false)
        {
            return None;
        }
        Some(Peer { local, remote })
    }

    pub(super) async fn share_clipboard(&self, path: &str, automatic: Option<u64>) -> Result<()> {
        if !self
            .properties(path, DEVICE)
            .is_some_and(|props| self.clipboard_supported(path, &props))
        {
            return Err("The peer does not advertise Bluetooth clipboard sharing".into());
        }
        if !self.clipboard.sending.borrow_mut().insert(path.into()) {
            return Err("A clipboard transfer to this device is already in progress".into());
        }
        struct Sending<'a>(&'a RefCell<BTreeSet<String>>, &'a str);
        impl Drop for Sending<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().remove(self.1);
            }
        }
        let _sending = Sending(&self.clipboard.sending, path);
        let owner = self.bluez_owner.borrow().clone();
        let peer = self.clipboard_peer(path).ok_or(
            "Clipboard sharing requires a trusted, authenticated Bluetooth Classic connection",
        )?;
        let generation = self.clipboard.generation.get();
        let allowed = || {
            *self.bluez_owner.borrow() == owner
                && automatic.is_none_or(|_| self.clipboard.auto.borrow().contains(path))
                && self.properties(path, DEVICE).is_some_and(|props| {
                    get::<String>(&props, "Address").eq_ignore_ascii_case(&peer.remote)
                        && trusted_bond(&props)
                        && self.clipboard_supported(path, &props)
                })
        };
        let current = || {
            generation == self.clipboard.generation.get()
                && automatic.is_none_or(|requested| requested == generation)
                && allowed()
        };

        // Check the selection generation again after each wait before sending its contents.
        let Some(payload) = self.read_clipboard(automatic.is_some()).await? else {
            return if automatic.is_some() {
                Ok(())
            } else {
                Err("The clipboard has no text or PNG image to send".into())
            };
        };
        if !current() {
            return Ok(());
        }
        let name = self
            .properties(path, DEVICE)
            .map(|props| get::<String>(&props, "Alias"))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| peer.remote.clone());
        if payload.offer.needs_confirmation() {
            let prompt = Prompt::new(
                "Share clipboard",
                &format!("Share the clipboard with {name}?"),
                &format!(
                    "{}. Estimated Bluetooth transmission time is about {:.1} seconds.",
                    offer_description(&payload.offer),
                    payload.offer.size as f64 / wire::BYTES_PER_SECOND as f64
                ),
                "_Share",
            );
            if prompt.response().await? != gtk::ResponseType::Accept || !current() {
                return Ok(());
            }
        }
        if self.clipboard_peer(path).is_none() {
            return Err("The authenticated Bluetooth Classic connection ended".into());
        }
        let socket = wire::connect(&peer).await.map_err(|error| {
            format!("Cannot reach clipboard sharing on {name}. Is its blueman.rs applet running? {error}")
        })?;
        if !current() {
            return Ok(());
        }
        wire::send_offer(&socket, &payload.offer).await?;
        if !current() {
            return Ok(());
        }
        classic_bluetooth::check_security(&socket)?;
        wire::timeout(
            wire::TRANSFER_TIMEOUT,
            wire::send_payload(&socket, &payload.bytes, allowed),
        )
        .await?;
        if automatic.is_none() {
            self.notify(
                "Clipboard shared",
                &glib::markup_escape_text(&name),
                "edit-paste-symbolic",
            );
        }
        Ok(())
    }

    fn accept_clipboard(
        self: &Rc<Self>,
        path: String,
        adapter: String,
        owner: &str,
        socket: OwnedFd,
    ) {
        if self.clipboard.receiving.get() || *self.bluez_owner.borrow() != owner {
            return;
        }
        if let Err(error) = classic_bluetooth::check_security(&socket) {
            crate::logging::write(
                4,
                format!("Clipboard connection rejected on {adapter}: {error}"),
            );
            return;
        }
        self.clipboard.receiving.set(true);
        let app = self.clone();
        let owner = owner.to_string();
        spawn(async move {
            let result = app
                .receive_clipboard(&path, &adapter, &owner, &socket)
                .await;
            app.clipboard.receiving.set(false);
            if let Err(error) = result {
                crate::logging::write(6, format!("Incoming clipboard transfer: {error}"));
            }
            Ok(())
        });
    }

    async fn receive_clipboard(
        &self,
        path: &str,
        adapter: &str,
        owner: &str,
        socket: &OwnedFd,
    ) -> Result<()> {
        let clipboard = self
            .clipboard
            .clipboard
            .borrow()
            .clone()
            .ok_or("Desktop clipboard is unavailable")?;
        let offer = wire::read_offer(socket).await?;
        let properties = self.bluetooth_bond(owner, adapter, path).await?;
        let mut remember = false;
        if !self.clipboard.receive_allowed.borrow().contains(path) {
            let name = get::<String>(&properties, "Alias");
            let prompt = Prompt::new(
                "Receive clipboard",
                &format!("Replace your clipboard with content from {name}?"),
                &offer_description(&offer),
                "_Receive",
            );
            prompt
                .0
                .add_button("Allow for This _Session", ALLOW_SESSION);
            match futures_lite::future::race(prompt.response(), wire::closed_before_accept(socket))
                .await?
            {
                gtk::ResponseType::Accept => (),
                ALLOW_SESSION => remember = true,
                _ => return Ok(()),
            }
        }
        self.bluetooth_bond(owner, adapter, path).await?;
        classic_bluetooth::check_security(socket)?;
        let generation = self.clipboard.generation.get();
        let bytes = wire::timeout(
            wire::TRANSFER_TIMEOUT,
            wire::receive_payload(socket, offer.size),
        )
        .await?;
        self.bluetooth_bond(owner, adapter, path).await?;
        if generation == self.clipboard.generation.get() {
            classic_bluetooth::check_security(socket)?;
            Payload { offer, bytes }.set_clipboards(&clipboard)?;
            if remember {
                self.clipboard
                    .receive_allowed
                    .borrow_mut()
                    .insert(path.into());
            }
            wire::applied(socket).await?;
        }
        Ok(())
    }
}

fn offer_description(offer: &Offer) -> String {
    let kind = match offer.kind {
        Kind::Text => "Text",
        Kind::Png => "PNG image",
    };
    let size = glib::format_size(offer.size as u64);
    format!("{kind}, {size}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an X11 display"]
    fn received_payload_populates_both_selections() {
        gtk::init().unwrap();
        let display = gdk::Display::default().unwrap();
        let clipboard = gtk::Clipboard::default(&display).unwrap();
        let primary = gtk::Clipboard::for_display(&display, &gdk::SELECTION_PRIMARY);
        clipboard.set_text("previous clipboard");
        primary.set_text("previous selection");

        let text = "Bluetooth clipboard ✓";
        Payload::new(Kind::Text, text.as_bytes().to_vec())
            .unwrap()
            .set_clipboards(&clipboard)
            .unwrap();
        let marker = gdk::Atom::intern(RECEIVED);
        for selection in [&clipboard, &primary] {
            assert_eq!(selection.wait_for_text().unwrap().as_str(), text);
            assert_eq!(selection.wait_for_contents(&marker).unwrap().data(), [1]);
        }

        let image =
            gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 1, 1).unwrap();
        image.fill(0x3970bfff);
        let png = image.save_to_bufferv("png", &[]).unwrap();
        Payload::new(Kind::Png, png.clone())
            .unwrap()
            .set_clipboards(&clipboard)
            .unwrap();
        let png_target = gdk::Atom::intern(PNG);
        for selection in [&clipboard, &primary] {
            assert_eq!(
                selection.wait_for_contents(&png_target).unwrap().data(),
                png
            );
            assert_eq!(selection.wait_for_contents(&marker).unwrap().data(), [1]);
        }
    }
}
