mod pending;
mod wire;
mod x11;

use super::{
    bluetooth_packet,
    bluetooth_service::{self, Discovery, Service},
    classic_bluetooth::{self, trusted_bond},
    *,
};
use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt;
use std::{
    os::fd::{AsRawFd, OwnedFd},
    time::{Duration, Instant},
};
use wire::Packet;
use x11rb::protocol::Event;

const SERVICE: Service = Service {
    uuid: "f65d08a0-c5bf-4384-8a01-b9cd35bbc6b2",
    path: "/org/blueman/Applet/MouseShare",
    name: "blueman.rs Mouse Sharing",
    psm: wire::PSM,
};
const EDGE_PUSH: f64 = 12.0;
const EDGE_BACKOFF: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum Side {
    Left = 0,
    Right = 1,
}

impl Side {
    fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    fn outward(self, dx: f64) -> f64 {
        match self {
            Self::Left => -dx,
            Self::Right => dx,
        }
    }
}

#[derive(Default)]
pub(super) struct Sharing {
    desktop: RefCell<Option<Rc<x11::Desktop>>>,
    events: RefCell<Option<glib::Source>>,
    listeners: RefCell<BTreeMap<String, (String, glib::Source)>>,
    owner: RefCell<String>,
    profile: RefCell<Option<gio::RegistrationId>>,
    discoveries: RefCell<BTreeMap<String, Discovery>>,
    placement: RefCell<Option<(String, Side)>>,
    session: RefCell<Option<Rc<Session>>>,
    last_exit: Cell<Option<Instant>>,
    edge_push: Cell<f64>,
    fraction: Cell<(f64, f64)>,
}

struct Session {
    path: String,
    side: Side,
    cancel: RefCell<Option<oneshot::Sender<()>>>,
    events: RefCell<Option<LocalInput>>,
}

struct LocalInput {
    pending: pending::Pending,
    wake: mpsc::Sender<()>,
}

impl Session {
    fn cancel(&self) {
        if let Some(cancel) = self.cancel.borrow_mut().take() {
            let _ = cancel.send(());
        }
    }

    fn send_event(&self, packet: Packet) {
        let mut events = self.events.borrow_mut();
        let Some(input) = events.as_mut() else { return };
        if !input.pending.push(packet, Instant::now()) {
            self.cancel();
            return;
        }
        // A pending wakeup already covers subsequent coalesced events.
        let _ = input.wake.try_send(());
    }
}

impl App {
    pub(super) fn watch_mouse_sharing(&self) {
        if gtk::gdk::Display::default()
            .is_none_or(|display| display.type_().name() != "GdkX11Display")
        {
            return;
        }
        let desktop = match x11::Desktop::open() {
            Ok(desktop) => Rc::new(desktop),
            Err(error) => {
                crate::logging::write(6, format!("Mouse sharing unavailable: {error}"));
                return;
            }
        };
        let source = glib::source::unix_fd_source_new(
            desktop.fd(),
            glib::IOCondition::IN | glib::IOCondition::ERR | glib::IOCondition::HUP,
            None,
            glib::Priority::DEFAULT,
            move |_, condition| {
                let failed = condition.intersects(glib::IOCondition::HUP | glib::IOCondition::ERR);
                let mut keep = !failed;
                with_app(|app| {
                    let result = if failed {
                        Err("X11 input connection closed".into())
                    } else {
                        app.handle_mouse_events()
                    };
                    if let Err(error) = result {
                        crate::logging::write(4, format!("Mouse sharing: {error}"));
                        app.stop_mouse_sharing();
                        app.mouse.desktop.borrow_mut().take();
                        app.refresh_view(None);
                        keep = false;
                    }
                });
                if keep {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            },
        );
        source.attach(None);
        *self.mouse.desktop.borrow_mut() = Some(desktop);
        *self.mouse.events.borrow_mut() = Some(source);
    }

    fn cancel_mouse_session(&self) {
        if let Some(session) = self.mouse.session.borrow().as_ref() {
            session.cancel();
        }
    }

    fn clear_mouse_bluetooth(&self) {
        self.cancel_mouse_session();
        for (_, (_, source)) in std::mem::take(&mut *self.mouse.listeners.borrow_mut()) {
            source.destroy();
        }
        self.mouse.discoveries.borrow_mut().clear();
        if let Some(profile) = self.mouse.profile.borrow_mut().take() {
            let owner = self.mouse.owner.borrow();
            if !owner.is_empty() && *owner == *self.bluez_owner.borrow() {
                if let Ok(path) = object_path(SERVICE.path) {
                    self.system.call(
                        Some(&owner),
                        "/org/bluez",
                        "org.bluez.ProfileManager1",
                        "UnregisterProfile",
                        Some(&(path,).to_variant()),
                        None,
                        gio::DBusCallFlags::NONE,
                        2000,
                        None::<&gio::Cancellable>,
                        |_| {},
                    );
                }
            }
            let _ = self.system.unregister_object(profile);
        }
    }

    pub(super) fn stop_mouse_sharing(&self) {
        self.clear_mouse_bluetooth();
        if let Some(desktop) = self.mouse.desktop.borrow().as_ref() {
            desktop.release_buttons();
        }
        if let Some(source) = self.mouse.events.borrow_mut().take() {
            source.destroy();
        }
    }

    pub(super) fn update_mouse_sharing(self: &Rc<Self>) {
        if self.mouse.desktop.borrow().is_none() {
            return;
        }
        let owner = self.bluez_owner.borrow().clone();
        if *self.mouse.owner.borrow() != owner {
            self.clear_mouse_bluetooth();
            self.mouse.placement.borrow_mut().take();
            if let Some(desktop) = self.mouse.desktop.borrow().as_ref() {
                let _ = desktop.watch_motion(false);
            }
            *self.mouse.owner.borrow_mut() = owner.clone();
        }
        if owner.is_empty() {
            return;
        }
        let lost_trust = self
            .mouse
            .placement
            .borrow()
            .as_ref()
            .is_some_and(|(path, _)| {
                !self
                    .properties(path, DEVICE)
                    .is_some_and(|props| trusted_bond(&props))
            });
        if lost_trust {
            self.mouse.placement.borrow_mut().take();
            if let Some(desktop) = self.mouse.desktop.borrow().as_ref() {
                let _ = desktop.watch_motion(false);
            }
        }
        if self.mouse.session.borrow().as_ref().is_some_and(|session| {
            !self
                .properties(&session.path, DEVICE)
                .is_some_and(|props| trusted_bond(&props) && get::<bool>(&props, "Connected"))
        }) {
            self.cancel_mouse_session();
        }

        let adapters: BTreeMap<_, _> = self
            .adapters()
            .into_iter()
            .filter(|(_, props)| get::<bool>(props, "Powered"))
            .filter_map(|(path, props)| Some((path, address(&get::<String>(&props, "Address"))?)))
            .collect();
        let mut listeners = self.mouse.listeners.borrow_mut();
        listeners.retain(|path, (address, source)| {
            let keep = adapters.get(path) == Some(address) && !source.is_destroyed();
            if !keep {
                source.destroy();
            }
            keep
        });
        for (adapter, address) in adapters {
            if listeners.contains_key(&adapter) {
                continue;
            }
            let fd = match classic_bluetooth::listen(&address, wire::PSM) {
                Ok(fd) => fd,
                Err(error) => {
                    crate::logging::write(
                        6,
                        format!("Mouse sharing listener on {adapter}: {error}"),
                    );
                    continue;
                }
            };
            let path = adapter.clone();
            let owner = owner.clone();
            let source = glib::source::unix_fd_source_new(
                fd.as_raw_fd(),
                glib::IOCondition::IN | glib::IOCondition::ERR | glib::IOCondition::HUP,
                None,
                glib::Priority::DEFAULT,
                move |_, condition| {
                    if condition.intersects(glib::IOCondition::ERR | glib::IOCondition::HUP) {
                        return glib::ControlFlow::Break;
                    }
                    if let Ok((socket, peer)) = classic_bluetooth::accept(&fd) {
                        with_app(|app| {
                            app.accept_mouse(peer.device_path(&path), &path, &owner, socket)
                        });
                    }
                    glib::ControlFlow::Continue
                },
            );
            source.attach(None);
            listeners.insert(adapter, (address, source));
        }
        if self.mouse.profile.borrow().is_none() && !listeners.is_empty() {
            match SERVICE.register(self, owner) {
                Ok(profile) => *self.mouse.profile.borrow_mut() = Some(profile),
                Err(error) => {
                    crate::logging::write(4, format!("Mouse sharing SDP advertisement: {error}"))
                }
            }
        }
        drop(listeners);
        self.update_service_discovery(SERVICE, |app| &app.mouse.discoveries);
    }

    fn mouse_peer_available(&self, path: &str, props: &Properties) -> bool {
        trusted_bond(props)
            && get::<bool>(props, "Connected")
            && bluetooth_service::supported(&self.mouse.discoveries, SERVICE, path, props)
    }

    pub(super) fn mouse_rows(&self, path: &str, props: &Properties) -> Vec<Row> {
        if self.mouse.desktop.borrow().is_none() || !self.mouse_peer_available(path, props) {
            return Vec::new();
        }
        let placement = self.mouse.placement.borrow();
        let selected = placement
            .as_ref()
            .filter(|(peer, _)| peer == path)
            .map(|(_, side)| *side);
        [
            (None, "Disable share"),
            (Some(Side::Left), "Share mouse (left)"),
            (Some(Side::Right), "Share mouse (right)"),
        ]
        .into_iter()
        .map(|(side, label)| {
            let mut row = Row::new(0, label, "", Action::ShareMouse(path.into(), side));
            row.toggle_type = Some("radio");
            row.toggle_state = Some(selected == side);
            row.tooltip = side.map(|_| {
                "Place this peer on this side and choose the opposite side on the peer.".into()
            });
            row
        })
        .collect()
    }

    pub(super) fn set_mouse_side(&self, path: &str, side: Option<Side>) -> Result<()> {
        let desktop = self
            .mouse
            .desktop
            .borrow()
            .clone()
            .ok_or("Mouse sharing requires X11")?;
        let mut placement = self.mouse.placement.borrow_mut();
        let selected = placement
            .as_ref()
            .filter(|(peer, _)| peer == path)
            .map(|(_, active)| *active);
        if selected == side {
            return Ok(());
        }
        if side.is_some()
            && !self
                .properties(path, DEVICE)
                .is_some_and(|p| self.mouse_peer_available(path, &p))
        {
            return Err("The trusted peer does not advertise Bluetooth mouse sharing".into());
        }
        desktop.watch_motion(side.is_some())?;
        self.cancel_mouse_session();
        *placement = side.map(|side| (path.into(), side));
        drop(placement);
        self.mouse.edge_push.set(0.0);
        self.refresh_view(None);
        Ok(())
    }

    fn handle_mouse_events(self: &Rc<Self>) -> Result<()> {
        let Some(desktop) = self.mouse.desktop.borrow().clone() else {
            return Ok(());
        };
        let mut edge_dx = 0.0;
        while let Some(event) = desktop.next_event()? {
            let session = self.mouse.session.borrow().clone();
            match event {
                Event::KeyPress(event) if desktop.return_shortcut(&event)? => {
                    self.cancel_mouse_session();
                }
                Event::XinputRawMotion(event) => {
                    let (dx, dy) = x11::motion(&event);
                    if let Some(session) = session {
                        if session.events.borrow().is_some() {
                            let (fx, fy) = self.mouse.fraction.get();
                            let (x, y) = (fx + dx, fy + dy);
                            self.mouse.fraction.set((x.fract(), y.fract()));
                            if x.abs() >= 1.0 || y.abs() >= 1.0 {
                                session.send_event(Packet::Motion(x as i16, y as i16));
                            }
                        }
                    } else {
                        edge_dx += dx;
                    }
                }
                Event::XinputButtonPress(event) | Event::XinputButtonRelease(event) => {
                    if let Some(session) = session.filter(|_| (1..=9).contains(&event.detail)) {
                        let down = event.event_type == x11rb::protocol::xinput::BUTTON_PRESS_EVENT;
                        let packet = match (event.detail, down) {
                            (4, true) => Packet::Scroll(0, -1),
                            (5, true) => Packet::Scroll(0, 1),
                            (6, true) => Packet::Scroll(-1, 0),
                            (7, true) => Packet::Scroll(1, 0),
                            (4..=7, false) => continue,
                            (button, down) => Packet::Button(button as u8, down),
                        };
                        session.send_event(packet);
                    }
                }
                Event::ConfigureNotify(_) => self.cancel_mouse_session(),
                _ => {}
            }
        }
        if edge_dx != 0.0 && self.mouse.session.borrow().is_none() {
            self.try_mouse_crossing(&desktop, edge_dx)?;
        }
        Ok(())
    }

    fn try_mouse_crossing(self: &Rc<Self>, desktop: &x11::Desktop, dx: f64) -> Result<()> {
        let Some((path, side)) = self.mouse.placement.borrow().clone() else {
            return Ok(());
        };
        if self
            .mouse
            .last_exit
            .get()
            .is_some_and(|exit| exit.elapsed() < EDGE_BACKOFF)
        {
            return Ok(());
        }
        let (x, y, buttons) = desktop.pointer()?;
        let geometry = desktop.geometry();
        let outward = side.outward(dx);
        if x != geometry.edge(side) || buttons || outward <= 0.0 {
            self.mouse.edge_push.set(0.0);
            return Ok(());
        }
        let pressure = self.mouse.edge_push.get() + outward;
        if pressure < EDGE_PUSH {
            self.mouse.edge_push.set(pressure);
            return Ok(());
        }
        self.mouse.edge_push.set(0.0);
        let allowed = self
            .properties(&path, DEVICE)
            .is_some_and(|p| self.mouse_peer_available(&path, &p));
        if allowed {
            self.start_mouse_session(path, side, move |app, session| async move {
                app.send_mouse(&session, geometry.normalize_y(y)).await
            });
        }
        Ok(())
    }

    fn start_mouse_session<Fut>(
        self: &Rc<Self>,
        path: String,
        side: Side,
        work: impl FnOnce(Rc<Self>, Rc<Session>) -> Fut + 'static,
    ) where
        Fut: Future<Output = Result<()>> + 'static,
    {
        let (cancel, canceled) = oneshot::channel();
        let session = Rc::new(Session {
            path,
            side,
            cancel: RefCell::new(Some(cancel)),
            events: RefCell::new(None),
        });
        *self.mouse.session.borrow_mut() = Some(session.clone());
        let app = self.clone();
        spawn(async move {
            let result = futures_lite::future::race(work(app.clone(), session), async {
                let _ = canceled.await;
                Ok(())
            })
            .await;
            app.mouse.session.borrow_mut().take();
            app.mouse.edge_push.set(0.0);
            app.mouse.last_exit.set(Some(Instant::now()));
            if let Err(error) = result {
                crate::logging::write(6, format!("Mouse sharing ended: {error}"));
            }
            Ok(())
        });
    }

    async fn send_mouse(&self, session: &Session, y: u16) -> Result<()> {
        let socket = self.connect_mouse(session, y).await.inspect_err(|error| {
            let detail = format!(
                "{error}\n\nCheck that the other applet is running and both devices select opposite sides for each other."
            );
            self.notify(
                "Could not share the mouse",
                &glib::markup_escape_text(&detail),
                "dialog-error",
            );
        })?;
        let desktop = self
            .mouse
            .desktop
            .borrow()
            .clone()
            .ok_or("X11 disconnected")?;
        let capture = desktop.capture().inspect_err(|error| {
            self.notify(
                "Could not capture the X11 pointer",
                &glib::markup_escape_text(&error.to_string()),
                "dialog-error",
            );
        })?;
        let (wake, mut receive) = mpsc::channel(1);
        self.mouse.fraction.set((0.0, 0.0));
        *session.events.borrow_mut() = Some(LocalInput {
            wake,
            pending: pending::Pending::default(),
        });
        let position = Self::forward_mouse(session, &socket, &mut receive).await;
        drop(capture);
        if let Ok(position) = position {
            let geometry = desktop.geometry();
            let x = match session.side {
                Side::Left => 2.min(geometry.width - 1),
                Side::Right => (geometry.width - 3).max(0),
            };
            desktop.place(x, geometry.position_y(position))?;
        }
        position.map(|_| ())
    }

    async fn forward_mouse(
        session: &Session,
        socket: &OwnedFd,
        receive: &mut mpsc::Receiver<()>,
    ) -> Result<u16> {
        loop {
            let next = session
                .events
                .borrow_mut()
                .as_mut()
                .and_then(|input| input.pending.pop(Instant::now()));
            let packet = if let Some(packet) = next {
                packet
            } else {
                if futures_lite::future::race(async { receive.next().await.is_some() }, async {
                    glib::timeout_future(wire::HEARTBEAT).await;
                    false
                })
                .await
                {
                    continue;
                }
                Packet::Heartbeat
            };
            // Hold at most one event in the Bluetooth stack. Wait for the
            // receiver to apply it before taking the latest local movement.
            match wire::exchange(socket, packet).await? {
                Packet::Ack => (),
                Packet::Return(y) => return Ok(y),
                _ => return Err("Unexpected packet from the mouse receiver".into()),
            }
        }
    }

    async fn connect_mouse(&self, session: &Session, y: u16) -> Result<OwnedFd> {
        let peer = self
            .authenticated_classic_peer(&session.path)
            .ok_or("An authenticated Classic connection is required to share the mouse")?;
        let socket = bluetooth_packet::connect(&peer, wire::PSM).await?;
        wire::send(&socket, Packet::Enter(session.side, y)).await?;
        if wire::receive(&socket).await? != Packet::Ready {
            return Err("The peer did not accept mouse sharing".into());
        }
        Ok(socket)
    }

    fn accept_mouse(self: &Rc<Self>, path: String, adapter: &str, owner: &str, socket: OwnedFd) {
        if self.mouse.session.borrow().is_some()
            || *self.bluez_owner.borrow() != owner
            || classic_bluetooth::check_security(&socket).is_err()
        {
            return;
        }
        let Some((selected, side)) = self.mouse.placement.borrow().clone() else {
            return;
        };
        if selected != path {
            return;
        }
        let adapter = adapter.to_owned();
        let owner = owner.to_owned();
        self.start_mouse_session(path, side, move |app, session| async move {
            app.receive_mouse(&session, &adapter, &owner, &socket).await
        });
    }

    async fn receive_mouse(
        &self,
        session: &Session,
        adapter: &str,
        owner: &str,
        socket: &OwnedFd,
    ) -> Result<()> {
        let Packet::Enter(side, y) = wire::receive(socket).await? else {
            return Err("Expected a Bluetooth mouse sharing request".into());
        };
        if side.opposite() != session.side {
            return Err("The peer must be placed on the opposite edge of the other display".into());
        }
        let peer = self.bluetooth_bond(owner, adapter, &session.path).await?;
        if !bluetooth_service::supported(&self.mouse.discoveries, SERVICE, &session.path, &peer) {
            return Err("The peer does not advertise Bluetooth mouse sharing".into());
        }
        classic_bluetooth::check_security(socket)?;
        let desktop = self
            .mouse
            .desktop
            .borrow()
            .clone()
            .ok_or("X11 disconnected")?;
        let mut pointer = x11::RemotePointer::enter(desktop, session.side, y)?;
        wire::send(socket, Packet::Ready).await?;
        loop {
            match wire::receive(socket).await? {
                Packet::Motion(x, y) => {
                    if let Some(position) = pointer.motion(x, y)? {
                        wire::send(socket, Packet::Return(position)).await?;
                        return Ok(());
                    }
                }
                Packet::Button(button, down) => pointer.button(button, down)?,
                Packet::Scroll(horizontal, vertical) => pointer.scroll(horizontal, vertical)?,
                Packet::Heartbeat => (),
                _ => return Err("Unexpected packet from the mouse sender".into()),
            }
            wire::send(socket, Packet::Ack).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io, os::fd::FromRawFd};

    #[test]
    fn slow_receiver_gets_one_event_at_a_time_with_batched_motion_and_wheel_input() {
        let mut fds = [-1; 2];
        assert_eq!(
            unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                    0,
                    fds.as_mut_ptr(),
                )
            },
            0
        );
        let (sender, receiver) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let (wake, mut read_wake) = mpsc::channel(1);
        let session = Session {
            path: "/test".into(),
            side: Side::Left,
            cancel: RefCell::new(None),
            events: RefCell::new(Some(LocalInput {
                wake,
                pending: pending::Pending::default(),
            })),
        };
        session.send_event(Packet::Motion(1, 0));
        glib::MainContext::new().block_on(async {
            let (result, ()) = futures_lite::future::zip(
                App::forward_mouse(&session, &sender, &mut read_wake),
                async {
                    assert_eq!(
                        wire::receive(&receiver).await.unwrap(),
                        Packet::Motion(1, 0)
                    );
                    for _ in 0..50 {
                        session.send_event(Packet::Motion(2, 1));
                    }
                    session.send_event(Packet::Button(1, true));
                    for _ in 0..50 {
                        session.send_event(Packet::Scroll(0, -1));
                    }
                    session.send_event(Packet::Button(1, false));
                    glib::timeout_future(Duration::from_millis(15)).await;
                    let mut byte = [0_u8];
                    assert_eq!(
                        unsafe {
                            libc::recv(
                                receiver.as_raw_fd(),
                                byte.as_mut_ptr().cast(),
                                1,
                                libc::MSG_PEEK,
                            )
                        },
                        -1
                    );
                    assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
                    wire::send(&receiver, Packet::Ack).await.unwrap();
                    assert_eq!(
                        wire::receive(&receiver).await.unwrap(),
                        Packet::Motion(100, 50)
                    );
                    wire::send(&receiver, Packet::Ack).await.unwrap();
                    assert_eq!(
                        wire::receive(&receiver).await.unwrap(),
                        Packet::Button(1, true)
                    );
                    wire::send(&receiver, Packet::Ack).await.unwrap();
                    assert_eq!(
                        wire::receive(&receiver).await.unwrap(),
                        Packet::Scroll(0, -50)
                    );
                    wire::send(&receiver, Packet::Ack).await.unwrap();
                    assert_eq!(
                        wire::receive(&receiver).await.unwrap(),
                        Packet::Button(1, false)
                    );
                    wire::send(&receiver, Packet::Return(25)).await.unwrap();
                },
            )
            .await;
            assert_eq!(result.unwrap(), 25);
        });
    }
}
