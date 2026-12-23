//! Tray-owned AirDrop sessions with receiving and radio cleanup on a worker thread.
use super::{discovery::Listed, sender::Target, *};
use std::net::SocketAddrV6;

#[derive(Clone, Copy)]
enum Start<'a> {
    Menu,
    Send(&'a str),
    Receive(&'a str),
}

pub(in crate::daemon) struct Session {
    pub worker: Rc<RefCell<super::worker::Worker>>,
    interface: RefCell<Option<String>>,
    concurrent: bool,
    local_name: String,
    automatic: bool,
    idle: RefCell<Option<glib::SourceId>>,
    stopping: Cell<bool>,
    offer: RefCell<Option<(u64, gtk::MessageDialog)>>,
    searching: Cell<bool>,
    peers: RefCell<Vec<Listed>>,
    incoming: RefCell<HashMap<u64, super::progress::Progress>>,
}

impl Session {
    fn cancel_idle(&self) {
        if let Some(timer) = self.idle.borrow_mut().take() {
            timer.remove();
        }
    }

    fn cancel_offer(&self, id: Option<u64>) {
        let dialog = {
            let mut offer = self.offer.borrow_mut();
            if offer
                .as_ref()
                .is_some_and(|(current, _)| id.is_none_or(|id| id == *current))
            {
                offer.take().map(|(_, dialog)| dialog)
            } else {
                None
            }
        };
        if let Some(dialog) = dialog {
            dialog.response(gtk::ResponseType::Cancel);
        }
    }

    fn auto_stop_after(self: &Rc<Self>, seconds: u32) {
        if self.stopping.get() || !self.incoming.borrow().is_empty() {
            return;
        }
        self.cancel_idle();
        let weak = Rc::downgrade(self);
        *self.idle.borrow_mut() = Some(glib::timeout_add_seconds_local_once(seconds, move || {
            let Some(session) = weak.upgrade() else {
                return;
            };
            session.idle.borrow_mut().take();
            with_app(|app| {
                let current = app
                    .airdrop
                    .session
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| Rc::ptr_eq(s, &session));
                if current
                    && session.incoming.borrow().is_empty()
                    && app.airdrop.sender.borrow().is_none()
                    && app.airdrop.chooser.borrow().is_none()
                {
                    app.end_airdrop_session();
                    app.refresh();
                }
            });
        }));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel_idle();
    }
}

impl App {
    fn airdrop_setup_adapter(&self, start: Start<'_>) -> Option<String> {
        let peer = match start {
            Start::Menu => return self.airdrop_adapter(),
            Start::Send(peer) | Start::Receive(peer) => peer,
        };
        let props = self.properties(peer, DEVICE)?;
        if get::<bool>(&props, "Blocked") || !supports_airdrop(&props) {
            return None;
        }
        let path = props.get("Adapter")?.get::<glib::variant::ObjectPath>()?;
        self.properties(path.as_str(), ADAPTER)
            .filter(|props| get::<bool>(props, "Powered"))?;
        Some(path.to_string())
    }

    pub(in crate::daemon) fn watch_airdrop_service(self: &Rc<Self>) {
        for (signal, arg) in [
            ("NameOwnerChanged", Some("org.blueman.AirDropRadio")),
            ("ActivatableServicesChanged", None),
        ] {
            self.system.signal_subscribe(
                Some("org.freedesktop.DBus"),
                Some("org.freedesktop.DBus"),
                Some(signal),
                Some("/org/freedesktop/DBus"),
                arg,
                gio::DBusSignalFlags::NONE,
                |_, _, _, _, _, _| with_app(|app| app.check_airdrop_service()),
            );
        }
        self.check_airdrop_service();
        self.schedule_radio_stop(180);
    }

    fn check_airdrop_service(self: &Rc<Self>) {
        let revision = self.airdrop.availability_revision.get().wrapping_add(1);
        self.airdrop.availability_revision.set(revision);
        let app = self.clone();
        spawn(async move {
            // Inspect the bus registry without activating the privileged daemon.
            let running = call(
                &app.system,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                ("org.blueman.AirDropRadio",).to_variant(),
            )
            .await
            .ok()
            .and_then(|reply| reply.get::<(bool,)>())
            .is_some_and(|(yes,)| yes);
            let installed = call(
                &app.system,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ListActivatableNames",
                ().to_variant(),
            )
            .await
            .ok()
            .and_then(|reply| reply.get::<(Vec<String>,)>())
            .is_some_and(|(names,)| names.iter().any(|name| name == "org.blueman.AirDropRadio"));
            if app.airdrop.availability_revision.get() == revision {
                app.airdrop.daemon_available.set(running || installed);
                app.refresh();
            }
            Ok(())
        });
    }

    pub(in crate::daemon) fn airdrop_interface(&self) -> Option<String> {
        self.airdrop
            .session
            .borrow()
            .as_ref()
            .filter(|s| !s.stopping.get())
            .and_then(|s| s.interface.borrow().clone())
    }

    pub(in crate::daemon) fn airdrop_receiving(&self) -> bool {
        self.airdrop
            .session
            .borrow()
            .as_ref()
            .is_some_and(|s| !s.incoming.borrow().is_empty())
    }

    pub(in crate::daemon) fn airdrop_row(&self) -> Row {
        let current = self.airdrop.session.borrow();
        let mut row = Row::new(
            74 << 8,
            "AirDrop mode",
            "network-wireless-symbolic",
            Action::AirDrop(current.is_none()),
        );
        row.toggle_type = Some("checkmark");
        row.toggle_state = Some(current.is_some());
        row.sensitive = !current.as_ref().is_some_and(|s| s.stopping.get())
            && self.airdrop.confirmation.borrow().is_none()
            && (current.is_some()
                || (self.airdrop.daemon_available.get()
                    && self.airdrop_setup_adapter(Start::Menu).is_some()));
        row.tooltip = Some(if let Some(session) = current.as_ref() {
            if session.stopping.get() {
                if session.concurrent {
                    "Stopping AirDrop…".into()
                } else {
                    "Restoring the previous Wi-Fi connection…".into()
                }
            } else if session.interface.borrow().is_some() {
                if session.concurrent {
                    "AirDrop is ready in concurrent mode. Wi-Fi stays connected. Incoming files go to Downloads.".into()
                } else {
                    "AirDrop is ready. Incoming files go to Downloads. Wi-Fi is restored after three idle minutes."
                        .into()
                }
            } else {
                "Starting AirDrop…".into()
            }
        } else if !self.airdrop.daemon_available.get() {
            "The AirDrop radio service is unavailable. Install airdrop-radio with its system D-Bus activation service.".into()
        } else if self.airdrop_setup_adapter(Start::Menu).is_none() {
            "Turn on a Bluetooth adapter that supports LE advertising to use AirDrop.".into()
        } else if let Some(error) = self.airdrop.error.borrow().as_ref() {
            error.clone()
        } else {
            "AirDrop starts on demand and shuts down after three idle minutes.".into()
        });
        row
    }

    pub(in crate::daemon) fn set_airdrop(self: &Rc<Self>, enabled: bool) -> Result<()> {
        if enabled {
            let app = self.clone();
            spawn(async move {
                if let Err(error) = app.ensure_airdrop(Start::Menu).await {
                    app.notify(
                        "AirDrop failed",
                        &glib::markup_escape_text(&error.to_string()),
                        "dialog-error",
                    );
                }
                Ok(())
            });
        } else {
            self.end_airdrop_session();
            self.refresh();
        }
        Ok(())
    }

    pub(in crate::daemon) fn auto_receive_airdrop(self: &Rc<Self>, peer: &str) {
        if !self.enabled("AirDrop")
            || self.airdrop_setup_adapter(Start::Receive(peer)).is_none()
            || self.airdrop.preparing.get()
            || self.airdrop.session.borrow().is_some()
            || self
                .airdrop
                .auto_retry_after
                .get()
                .is_some_and(|until| until > std::time::Instant::now())
        {
            return;
        }
        self.airdrop.auto_retry_after.set(Some(
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        ));
        let app = self.clone();
        let peer = peer.to_owned();
        spawn(async move {
            if let Err(error) = app.ensure_airdrop(Start::Receive(&peer)).await {
                app.notify(
                    "AirDrop unavailable",
                    &glib::markup_escape_text(&error.to_string()),
                    "dialog-error",
                );
            }
            Ok(())
        });
    }

    fn schedule_radio_stop(self: &Rc<Self>, seconds: u32) {
        if let Some(timer) = self.airdrop.service_idle.borrow_mut().take() {
            timer.remove();
        }
        let weak = Rc::downgrade(self);
        *self.airdrop.service_idle.borrow_mut() =
            Some(glib::timeout_add_seconds_local_once(seconds, move || {
                let Some(app) = weak.upgrade() else { return };
                app.airdrop.service_idle.borrow_mut().take();
                if app.airdrop.session.borrow().is_some() || app.airdrop.preparing.get() {
                    return;
                }
                let app = app.clone();
                spawn(async move {
                    let owned = call(
                        &app.system,
                        "org.freedesktop.DBus",
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus",
                        "NameHasOwner",
                        ("org.blueman.AirDropRadio",).to_variant(),
                    )
                    .await?
                    .get::<(bool,)>()
                    .is_some_and(|(yes,)| yes);
                    if owned {
                        if let Err(error) = app
                            .system
                            .call_future(
                                Some("org.blueman.AirDropRadio"),
                                "/org/blueman/AirDropRadio",
                                "org.blueman.AirDropRadio.Radio1",
                                "ShutdownIfIdle",
                                Some(&().to_variant()),
                                None,
                                gio::DBusCallFlags::NO_AUTO_START,
                                5000,
                            )
                            .await
                        {
                            crate::logging::write(4, format!("AirDrop idle shutdown: {error}"));
                        }
                    }
                    Ok(())
                });
            }));
    }

    async fn ensure_airdrop(self: &Rc<Self>, start: Start<'_>) -> Result<()> {
        while self.airdrop.preparing.get()
            || self
                .airdrop
                .session
                .borrow()
                .as_ref()
                .is_some_and(|s| s.stopping.get())
        {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
        }
        if self.airdrop_setup_adapter(start).is_none() {
            return Err("No powered Bluetooth adapter or AirDrop advertisement is available for this request".into());
        }
        if self.airdrop_interface().is_some() {
            return Ok(());
        }
        if !self.enabled("AirDrop") {
            return Err("AirDrop is disabled".into());
        }
        if let Some(timer) = self.airdrop.service_idle.borrow_mut().take() {
            timer.remove();
        }
        self.airdrop.preparing.set(true);
        let generation = self.airdrop.setup_generation.get();
        let result = async {
            if self.airdrop.session.borrow().is_none() {
                let report = call(&self.system, "org.blueman.AirDropRadio", "/org/blueman/AirDropRadio",
                    "org.blueman.AirDropRadio.Radio1", "ProbeMode", ("concurrent",).to_variant()).await?;
                let (text,) = report.get::<(String,)>().ok_or("Invalid AirDrop radio report")?;
                let report: serde_json::Value = serde_json::from_str(&text)?;
                let concurrent = report["mode"] == "concurrent" && report["hardware"] == true
                    && report["card"]["go_beside_station"] == true
                    && matches!(report["status"].as_str(), Some("tested" | "untested"))
                    && report["missing"].as_array().is_some_and(Vec::is_empty);
                if !concurrent {
                    if matches!(start, Start::Receive(_)) {
                        return Err("Turn on AirDrop mode manually to allow exclusive Wi-Fi use".into());
                    }
                    if self.airdrop_setup_adapter(start).is_none() {
                        return Err("The Bluetooth adapter or AirDrop peer is no longer available".into());
                    }
                    let dialog = gtk::MessageDialog::builder().title("Enable AirDrop?")
                        .text("AirDrop requires temporarily disconnecting Wi-Fi")
                        .secondary_text("Concurrent mode is unavailable. Wi-Fi will be restored when AirDrop shuts down after three minutes without transfers.")
                        .message_type(gtk::MessageType::Question).build();
                    dialog.add_buttons(&[("Cancel", gtk::ResponseType::Cancel), ("_Enable", gtk::ResponseType::Accept)]);
                    let (send, receive) = futures_channel::oneshot::channel();
                    let send = RefCell::new(Some(send));
                    dialog.connect_response(move |dialog, response| {
                        if let Some(send) = send.borrow_mut().take() { let _ = send.send(response == gtk::ResponseType::Accept); }
                        dialog.hide();
                    });
                    *self.airdrop.confirmation.borrow_mut() = Some(dialog.clone());
                    dialog.show(); dialog.present();
                    let accepted = receive.await.unwrap_or(false);
                    self.airdrop.confirmation.borrow_mut().take();
                    dismiss(&dialog);
                    if !accepted { return Err("AirDrop canceled".into()); }
                }
                if self.airdrop.setup_generation.get() != generation || !self.enabled("AirDrop") {
                    return Err("AirDrop setup canceled".into());
                }
                let adapter = self.airdrop_setup_adapter(start)
                    .ok_or("The Bluetooth adapter or AirDrop peer is no longer available")?;
                self.begin_airdrop_session(concurrent, &adapter, matches!(start, Start::Receive(_)))?;
            }
            loop {
                let session = self.airdrop.session.borrow().clone().ok_or_else(|| self.airdrop.error.borrow().clone().unwrap_or_else(|| "AirDrop setup failed".into()))?;
                if session.stopping.get() { return Err("AirDrop setup canceled".into()); }
                if session.interface.borrow().is_some() { return Ok(()); }
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
            }
        }.await;
        self.airdrop.preparing.set(false);
        if result.is_err() {
            self.schedule_radio_stop(180);
        }
        self.refresh();
        result
    }

    fn begin_airdrop_session(
        self: &Rc<Self>,
        concurrent: bool,
        adapter: &str,
        automatic: bool,
    ) -> Result<()> {
        if !self.airdrop.daemon_available.get() {
            return Err("The AirDrop radio service is unavailable".into());
        }
        if self.airdrop.session.borrow().is_some() {
            return Ok(());
        }
        self.airdrop.error.borrow_mut().take();
        let mut name = String::from("Bluetooth host");
        if let Some(props) = self.properties(adapter, ADAPTER) {
            let alias = get::<String>(&props, "Alias");
            if !alias.trim().is_empty() {
                name = alias;
            }
        }
        let (worker, mut events) = super::worker::Worker::start(concurrent, name.clone())?;
        let session = Rc::new(Session {
            worker: Rc::new(RefCell::new(worker)),
            concurrent,
            local_name: name,
            automatic,
            idle: RefCell::new(None),
            interface: RefCell::new(None),
            stopping: Cell::new(false),
            offer: RefCell::new(None),
            searching: Cell::new(false),
            peers: RefCell::new(Vec::new()),
            incoming: RefCell::new(HashMap::new()),
        });
        *self.airdrop.session.borrow_mut() = Some(session.clone());
        self.refresh();
        let app = self.clone();
        spawn(async move {
            use super::worker::Event;
            use futures_util::StreamExt;
            let outcome = loop {
                match events.next().await {
                    Some(Event::Ready { interface })
                        if !session.stopping.get() && session.interface.borrow().is_none() =>
                    {
                        *session.interface.borrow_mut() = Some(interface);
                        session.auto_stop_after(180);
                        app.refresh();
                    }
                    Some(Event::Peers(result)) => {
                        session.searching.set(false);
                        app.cancel_airdrop();
                        if !session.stopping.get() {
                            match result {
                                Ok(peers) => *session.peers.borrow_mut() = peers,
                                Err(error) => app.notify(
                                    "AirDrop discovery failed",
                                    &glib::markup_escape_text(&error),
                                    "dialog-information",
                                ),
                            }
                            session.auto_stop_after(180);
                            app.refresh();
                        }
                    }
                    Some(Event::Offer(request)) => {
                        app.offer_airdrop(&session, request);
                    }
                    Some(Event::Progress { id, bytes, total }) => {
                        if let Some(progress) = session.incoming.borrow().get(&id) {
                            progress.update("Receiving files…", Some((bytes, total)));
                        }
                    }
                    Some(Event::Received { id, paths }) => {
                        let progress = session.incoming.borrow_mut().remove(&id);
                        if let Some(progress) = progress {
                            session.auto_stop_after(180);
                            let names = paths
                                .iter()
                                .filter_map(|p| p.file_name())
                                .map(|n| n.to_string_lossy().into_owned())
                                .collect::<Vec<_>>()
                                .join("\n");
                            progress.complete("AirDrop received", &names, paths);
                        }
                        app.refresh();
                    }
                    Some(Event::TransferFinished { id, error }) => {
                        session.cancel_offer(Some(id));
                        let progress = session.incoming.borrow_mut().remove(&id);
                        if let Some(progress) = progress {
                            session.auto_stop_after(180);
                            if let Some(error) = error.filter(|_| !session.stopping.get()) {
                                let title = if progress.canceled.get() {
                                    "AirDrop receive canceled"
                                } else {
                                    "AirDrop receive failed"
                                };
                                app.notify(
                                    title,
                                    &glib::markup_escape_text(&error),
                                    "dialog-information",
                                );
                            }
                        }
                        app.refresh();
                    }
                    Some(Event::Finished(result)) => break result,
                    Some(Event::Ready { .. }) => {}
                    None => break Err("AirDrop worker ended unexpectedly".into()),
                }
            };
            session.cancel_offer(None);
            let current = app
                .airdrop
                .session
                .borrow()
                .as_ref()
                .is_some_and(|s| Rc::ptr_eq(s, &session));
            if current {
                session.cancel_idle();
                if session.automatic {
                    let cooldown = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let previous = app.airdrop.auto_retry_after.get().unwrap_or(cooldown);
                    app.airdrop
                        .auto_retry_after
                        .set(Some(previous.max(cooldown)));
                }
                session.incoming.borrow_mut().clear();
                app.airdrop.session.borrow_mut().take();
                app.schedule_radio_stop(if session.stopping.get() { 1 } else { 180 });
                app.cancel_airdrop();
                if let Err(message) = outcome {
                    *app.airdrop.error.borrow_mut() = Some(message.clone());
                    if !app.airdrop.preparing.get() && !session.stopping.get() {
                        app.notify(
                            "AirDrop failed",
                            &glib::markup_escape_text(&message),
                            "dialog-error",
                        );
                    }
                }
                app.refresh();
            }
            Ok(())
        });
        Ok(())
    }

    fn offer_airdrop(
        self: &Rc<Self>,
        session: &Rc<Session>,
        request: owly_airdrop::driver::receiver::Request,
    ) {
        if session.stopping.get() || session.offer.borrow().is_some() {
            return; // Dropping the request declines it.
        }
        let id = request.id;
        let peer = request.peer;
        let name: String = request
            .ask
            .sender_computer_name
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        let dialog = gtk::MessageDialog::builder()
            .title("Incoming AirDrop")
            .text(format!("Accept an AirDrop from {name}?"))
            .secondary_text(format!(
                "Verify the sender before accepting. AWDL endpoint {peer}"
            ))
            .message_type(gtk::MessageType::Question)
            .build();
        dialog.add_buttons(&[
            ("Decline", gtk::ResponseType::Cancel),
            ("_Accept", gtk::ResponseType::Accept),
        ]);
        let request = RefCell::new(Some(request));
        let weak = Rc::downgrade(session);
        dialog.connect_response(move |dialog, response| {
            let request = request.borrow_mut().take();
            if let Some(session) = weak.upgrade() {
                session.offer.borrow_mut().take();
                if let Some(request) = request
                    .filter(|_| response == gtk::ResponseType::Accept && !session.stopping.get())
                {
                    with_app(|app| {
                        session.cancel_idle();
                        let worker = session.worker.clone();
                        let progress = super::progress::Progress::new(
                            &app.session,
                            "AirDrop receiving",
                            move || worker.borrow().cancel(id),
                        );
                        progress.update("Accepting the incoming transfer…", None);
                        session.incoming.borrow_mut().insert(id, progress);
                        request.accept();
                        app.refresh();
                    });
                }
            }
            dialog.hide();
            let dialog = dialog.clone();
            glib::idle_add_local_once(move || dismiss(&dialog));
        });
        *session.offer.borrow_mut() = Some((id, dialog.clone()));
        dialog.show();
        dialog.present();
    }

    pub(in crate::daemon) fn end_airdrop_session(&self) {
        self.airdrop
            .setup_generation
            .set(self.airdrop.setup_generation.get().wrapping_add(1));
        let chooser = self.airdrop.chooser.borrow_mut().take();
        if let Some(chooser) = chooser {
            chooser.destroy();
        }
        let dialog = self.airdrop.confirmation.borrow_mut().take();
        if let Some(dialog) = dialog {
            dialog.response(gtk::ResponseType::Cancel);
            dismiss(&dialog);
        }
        self.cancel_airdrop();
        if let Some(child) = self.airdrop.sender.borrow().as_ref() {
            child.borrow().stop();
        }
        let session = self.airdrop.session.borrow().clone();
        if let Some(session) = session {
            if !session.stopping.replace(true) {
                session.cancel_idle();
                session.cancel_offer(None);
                session.worker.borrow().stop();
            }
        }
    }

    pub(in crate::daemon) fn airdrop_find_row(&self) -> Row {
        let session = self.airdrop.session.borrow();
        let searching = session.as_ref().is_some_and(|s| s.searching.get());
        let mut row = Row::new(
            73 << 8,
            if searching {
                "Looking for AirDrop devices…"
            } else {
                "_Find AirDrop devices…"
            },
            "edit-find-symbolic",
            Action::FindAirDropDevices,
        );
        row.sensitive = self.airdrop_can_send() && self.airdrop_adapter().is_some();
        row
    }

    pub(in crate::daemon) fn find_airdrop_devices(self: &Rc<Self>) -> Result<()> {
        if !self.enabled("AirDrop") || !self.airdrop_find_row().sensitive {
            return Err("AirDrop discovery is unavailable".into());
        }
        let app = self.clone();
        spawn(async move {
            let result: Result<()> = async {
                app.ensure_airdrop(Start::Menu).await?;
                if !app.airdrop_can_send() {
                    return Ok(());
                }
                let session = app
                    .airdrop
                    .session
                    .borrow()
                    .clone()
                    .ok_or("AirDrop session ended")?;
                app.begin_airdrop()?;
                if let Err(error) = session.worker.borrow().discover() {
                    app.cancel_airdrop();
                    return Err(error.into());
                }
                session.searching.set(true);
                session.peers.borrow_mut().clear();
                session.cancel_idle();
                app.refresh();
                Ok(())
            }
            .await;
            if let Err(error) = result {
                app.notify(
                    "AirDrop discovery failed",
                    &glib::markup_escape_text(&error.to_string()),
                    "dialog-error",
                );
            }
            Ok(())
        });
        Ok(())
    }

    pub(in crate::daemon) fn airdrop_peer_rows(&self) -> Vec<Row> {
        let session = self.airdrop.session.borrow();
        let Some(session) = session.as_ref().filter(|s| !s.stopping.get()) else {
            return Vec::new();
        };
        let can_send = self.airdrop_can_send();
        let peers = session.peers.borrow();
        peers
            .iter()
            .enumerate()
            .map(|(index, peer)| {
                let name = peer_name(&peer.name);
                let mut device = Row::new(
                    (26 << 8) + index as i32,
                    &name,
                    "network-wireless-symbolic",
                    Action::None,
                );
                device.tooltip = Some(format!("AirDrop receiver at {}", peer.addr));
                device.children.push(Self::airdrop_send_action(
                    Action::SendAirDropTo(peer.addr),
                    can_send,
                ));
                device
            })
            .collect()
    }

    fn airdrop_can_send(&self) -> bool {
        self.airdrop.daemon_available.get()
            && self.airdrop.sender.borrow().is_none()
            && self.airdrop.chooser.borrow().is_none()
            && !self.airdrop.preparing.get()
            && self
                .airdrop
                .session
                .borrow()
                .as_ref()
                .is_none_or(|session| !session.searching.get() && !session.stopping.get())
            && !self.airdrop_receiving()
    }

    fn airdrop_send_action(action: Action, sensitive: bool) -> Row {
        let mut row = Row::new(
            0,
            "Send _files via AirDrop…",
            "blueman-send-symbolic",
            action,
        );
        row.sensitive = sensitive;
        row
    }

    pub(in crate::daemon) fn airdrop_send_row(&self, peer: &str) -> Row {
        Self::airdrop_send_action(
            Action::SendAirDrop(peer.to_owned()),
            self.airdrop_can_send() && self.airdrop_setup_adapter(Start::Send(peer)).is_some(),
        )
    }

    pub(in crate::daemon) fn choose_airdrop_files(self: &Rc<Self>, peer: &str) -> Result<()> {
        if self.airdrop_setup_adapter(Start::Send(peer)).is_none() {
            return Err("The device is no longer advertising AirDrop".into());
        }
        let props = self
            .properties(peer, DEVICE)
            .ok_or("The Bluetooth device is unavailable")?;
        let name = get::<String>(&props, "Name");
        if name.trim().is_empty() {
            return Err(
                "The Bluetooth device has no name. Find nearby AirDrop devices to select it."
                    .into(),
            );
        }
        self.choose_airdrop_target(Target::BluetoothName(name), Some(peer.to_owned()))
    }

    pub(in crate::daemon) fn choose_airdrop_peer_files(
        self: &Rc<Self>,
        address: SocketAddrV6,
    ) -> Result<()> {
        let session = self
            .airdrop
            .session
            .borrow()
            .clone()
            .ok_or("AirDrop session ended")?;
        let peer = session
            .peers
            .borrow()
            .iter()
            .find(|peer| peer.addr == address)
            .cloned()
            .ok_or("AirDrop receiver is no longer listed")?;
        self.choose_airdrop_target(Target::Discovered(peer), None)
    }

    fn choose_airdrop_target(self: &Rc<Self>, target: Target, peer: Option<String>) -> Result<()> {
        if !self.enabled("AirDrop") || !self.airdrop_can_send() {
            return Err("AirDrop sending is unavailable".into());
        }
        let chooser = gtk::FileChooserNative::new(
            Some("Send files via AirDrop"),
            None::<&gtk::Window>,
            gtk::FileChooserAction::Open,
            Some("Send"),
            Some("Cancel"),
        );
        chooser.set_select_multiple(true);
        if let Some(session) = self.airdrop.session.borrow().as_ref() {
            session.cancel_idle();
        }
        chooser.connect_response(move |dialog, response| {
            with_app(|app| {
                app.airdrop.chooser.borrow_mut().take();
                if let Some(session) = app.airdrop.session.borrow().as_ref() {
                    session.auto_stop_after(180);
                }
                app.refresh();
            });
            if response == gtk::ResponseType::Accept {
                let files = dialog.filenames();
                with_app(|app| {
                    let app = app.clone();
                    let target = target.clone();
                    let peer = peer.clone();
                    spawn(async move {
                        let result = async {
                            if files.is_empty() {
                                return Ok(());
                            }
                            if let Some(peer) = peer.as_deref() {
                                app.ensure_airdrop(Start::Send(peer)).await?;
                            }
                            app.send_airdrop_files(target, files)
                        }
                        .await;
                        if let Err(error) = result {
                            if let Some(session) = app.airdrop.session.borrow().as_ref() {
                                session.auto_stop_after(180);
                            }
                            app.notify(
                                "AirDrop send failed",
                                &glib::markup_escape_text(&error.to_string()),
                                "dialog-error",
                            );
                        }
                        Ok(())
                    });
                });
            }
            let dialog = dialog.clone();
            glib::idle_add_local_once(move || dialog.destroy());
        });
        *self.airdrop.chooser.borrow_mut() = Some(chooser.clone());
        chooser.show();
        self.refresh();
        Ok(())
    }

    fn send_airdrop_files(
        self: &Rc<Self>,
        target: Target,
        files: Vec<std::path::PathBuf>,
    ) -> Result<()> {
        let interface = self
            .airdrop_interface()
            .ok_or("AirDrop is no longer ready")?;
        if files.is_empty() {
            return Ok(());
        }
        if !self.airdrop_can_send() {
            return Err("AirDrop is busy or unavailable".into());
        }
        if let Some(session) = self.airdrop.session.borrow().as_ref() {
            session.cancel_idle();
        }
        if matches!(&target, Target::BluetoothName(_)) {
            self.begin_airdrop()?;
        }
        let name = peer_name(target.name());
        let local_name = self
            .airdrop
            .session
            .borrow()
            .as_ref()
            .ok_or("AirDrop session ended")?
            .local_name
            .clone();
        let (sender, mut events) =
            match super::sender::Worker::start(interface, local_name, target, files) {
                Ok(worker) => worker,
                Err(error) => {
                    self.cancel_airdrop();
                    return Err(error.into());
                }
            };
        let sender = Rc::new(RefCell::new(sender));
        *self.airdrop.sender.borrow_mut() = Some(sender.clone());
        self.refresh();
        let app = self.clone();
        let cancel_sender = sender.clone();
        let progress = super::progress::Progress::new(&self.session, "AirDrop", move || {
            cancel_sender.borrow().stop();
        });
        progress.update(&format!("Looking for {name}…"), None);
        spawn(async move {
            use super::sender::Event;
            use futures_util::StreamExt;
            use owly_airdrop::proto::sender::Outcome;
            let outcome = loop {
                match events.next().await {
                    Some(Event::RecipientFound { name, address }) => {
                        let dialog = gtk::MessageDialog::builder()
                            .title("Confirm AirDrop recipient")
                            .text(format!("Send files to {}?", peer_name(&name)))
                            .secondary_text(format!("Verify the advertised name and endpoint before sending. AWDL endpoint {address}"))
                            .message_type(gtk::MessageType::Question).build();
                        dialog.add_buttons(&[
                            ("Cancel", gtk::ResponseType::Cancel),
                            ("_Send", gtk::ResponseType::Accept),
                        ]);
                        let sender = sender.clone();
                        dialog.connect_response(move |dialog, response| {
                            sender
                                .borrow_mut()
                                .confirm(response == gtk::ResponseType::Accept);
                            dialog.hide();
                            with_app(|app| {
                                app.airdrop.confirmation.borrow_mut().take();
                                app.refresh();
                            });
                            let dialog = dialog.clone();
                            glib::idle_add_local_once(move || dismiss(&dialog));
                        });
                        *app.airdrop.confirmation.borrow_mut() = Some(dialog.clone());
                        dialog.show();
                        dialog.present();
                    }
                    Some(Event::Asking) => {
                        progress.update("Waiting for the receiver to accept…", None)
                    }
                    Some(Event::Progress { bytes, total }) => {
                        progress.update("Sending files via AirDrop…", Some((bytes, Some(total))))
                    }
                    Some(Event::Finished(result)) => break Some(result),
                    Some(Event::Canceled) => break None,
                    None => break Some(Err("AirDrop sender ended unexpectedly".into())),
                }
            };
            let dialog = app.airdrop.confirmation.borrow_mut().take();
            if let Some(dialog) = dialog {
                dismiss(&dialog);
            }
            sender.borrow_mut().join();
            app.airdrop.sender.borrow_mut().take();
            if let Some(session) = app.airdrop.session.borrow().as_ref() {
                session.auto_stop_after(180);
            }
            app.cancel_airdrop();
            let failure = match outcome {
                Some(Err(error)) | Some(Ok(Outcome::Failed(error))) => Some(error),
                Some(Ok(Outcome::Delivered | Outcome::Declined)) | None => None,
            };
            if let Some(error) =
                failure.filter(|_| !progress.canceled.get() && app.airdrop_interface().is_some())
            {
                progress.complete(
                    "AirDrop send failed",
                    &format!("Make sure the receiver has AirDrop enabled and retry.\n{error}"),
                    Vec::new(),
                );
            } else {
                drop(progress);
            }
            app.refresh();
            Ok(())
        });
        Ok(())
    }
}

fn peer_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
    if name.trim().is_empty() {
        "Unknown AirDrop device".into()
    } else {
        name
    }
}
