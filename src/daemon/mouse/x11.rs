use super::{Side, *};
use std::os::fd::AsRawFd;
use x11rb::{
    connection::Connection,
    protocol::{
        xfixes::ConnectionExt as _,
        xinput::{self, ConnectionExt as _},
        xproto::{self, ConnectionExt as _, EventMask, GrabMode, GrabStatus, KeyButMask, ModMask},
        xtest::ConnectionExt as _,
        Event,
    },
    rust_connection::RustConnection,
    CURRENT_TIME, NONE,
};

pub(super) struct Desktop {
    conn: RustConnection,
    root: u32,
    escape: u8,
    injected_buttons: Cell<u16>,
    geometry: Cell<Geometry>,
}

#[derive(Clone, Copy)]
pub(super) struct Geometry {
    pub width: i16,
    pub height: i16,
}

impl Geometry {
    fn new(width: u16, height: u16) -> Self {
        let axis = |value: u16| value.clamp(1, i16::MAX as u16) as i16;
        Self {
            width: axis(width),
            height: axis(height),
        }
    }

    pub fn edge(self, side: Side) -> i16 {
        match side {
            Side::Left => 0,
            Side::Right => self.width - 1,
        }
    }

    pub fn normalize_y(self, y: i16) -> u16 {
        (u32::from(y.clamp(0, self.height - 1) as u16) * u32::from(u16::MAX)
            / u32::from((self.height - 1).max(1) as u16)) as u16
    }

    pub fn position_y(self, fraction: u16) -> i16 {
        ((u32::from(fraction) * u32::from((self.height - 1) as u16) + u32::from(u16::MAX) / 2)
            / u32::from(u16::MAX)) as i16
    }
}

impl Desktop {
    pub fn open() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let version = conn.xinput_xi_query_version(2, 2)?.reply()?;
        if (version.major_version, version.minor_version) < (2, 1) {
            return Err("XInput 2.1 is required".into());
        }
        let fixes = conn.xfixes_query_version(5, 0)?.reply()?;
        if fixes.major_version < 4 {
            return Err("XFixes 4 is required".into());
        }
        conn.xtest_get_version(2, 2)?.reply()?;
        let setup = conn.setup();
        let screen = &setup.roots[screen];
        let root = screen.root;
        let geometry = Geometry::new(screen.width_in_pixels, screen.height_in_pixels);
        conn.change_window_attributes(
            root,
            &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?
        .check()?;
        let keymap = conn
            .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)?
            .reply()?;
        let escape = keymap
            .keysyms
            .chunks_exact(usize::from(keymap.keysyms_per_keycode).max(1))
            .position(|row| row.contains(&0xff1b))
            .map(|index| setup.min_keycode + index as u8)
            .ok_or("X11 Escape key is unavailable")?;
        Ok(Self {
            conn,
            root,
            escape,
            injected_buttons: Cell::new(0),
            geometry: Cell::new(geometry),
        })
    }

    pub fn fd(&self) -> std::os::fd::RawFd {
        self.conn.stream().as_raw_fd()
    }

    pub fn watch_motion(&self, enabled: bool) -> Result<()> {
        self.conn
            .xinput_xi_select_events(
                self.root,
                &[xinput::EventMask {
                    deviceid: xinput::Device::ALL_MASTER.into(),
                    mask: if enabled {
                        vec![xinput::XIEventMask::RAW_MOTION]
                    } else {
                        Vec::new()
                    },
                }],
            )?
            .check()?;
        Ok(())
    }

    pub fn next_event(&self) -> Result<Option<Event>> {
        let event = self.conn.poll_for_event()?;
        if let Some(Event::ConfigureNotify(change)) = &event {
            if change.window == self.root {
                self.geometry
                    .set(Geometry::new(change.width, change.height));
            }
        }
        Ok(event)
    }

    pub fn is_escape(&self, key: u8) -> bool {
        key == self.escape
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry.get()
    }

    pub fn pointer(&self) -> Result<(i16, i16, bool)> {
        let p = self.conn.query_pointer(self.root)?.reply()?;
        let buttons = KeyButMask::BUTTON1
            | KeyButMask::BUTTON2
            | KeyButMask::BUTTON3
            | KeyButMask::BUTTON4
            | KeyButMask::BUTTON5;
        Ok((p.root_x, p.root_y, u16::from(p.mask & buttons) != 0))
    }

    pub fn place(&self, x: i16, y: i16) -> Result<()> {
        self.conn.warp_pointer(NONE, self.root, 0, 0, 0, 0, x, y)?;
        self.conn.flush()?;
        Ok(())
    }

    fn button(&self, button: u8, down: bool) -> Result<()> {
        let event = if down {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        self.conn
            .xtest_fake_input(event, button, CURRENT_TIME, self.root, 0, 0, 0)?;
        self.conn.flush()?;
        let bit = 1 << button;
        let held = self.injected_buttons.get();
        self.injected_buttons
            .set(if down { held | bit } else { held & !bit });
        Ok(())
    }

    pub fn release_buttons(&self) {
        let held = self.injected_buttons.get();
        for button in 1..=9 {
            if held & (1_u16 << button) != 0_u16 {
                let _ = self.button(button, false);
            }
        }
    }

    pub fn capture(self: &Rc<Self>) -> Result<Capture> {
        let escape = Escape::new(self.clone())?;
        let (x, y, _) = self.pointer()?;
        let pointer = self
            .conn
            .xinput_xi_get_client_pointer(NONE)?
            .reply()?
            .deviceid;
        let mask = xinput::XIEventMask::RAW_MOTION
            | xinput::XIEventMask::BUTTON_PRESS
            | xinput::XIEventMask::BUTTON_RELEASE;
        let grab = self
            .conn
            .xinput_xi_grab_device(
                self.root,
                CURRENT_TIME,
                NONE,
                pointer,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                xinput::GrabOwner::NO_OWNER,
                &[mask.into()],
            )?
            .reply()?;
        if grab.status != GrabStatus::SUCCESS {
            return Err("The X11 pointer is already grabbed".into());
        }
        let capture = Capture {
            desktop: self.clone(),
            _escape: escape,
            pointer,
            restore: (x, y),
        };
        self.conn.xfixes_hide_cursor(self.root)?.check()?;
        Ok(capture)
    }
}

pub(super) fn motion(event: &xinput::RawMotionEvent) -> (f64, f64) {
    let mask = event.valuator_mask.first().copied().unwrap_or_default();
    let mut values = event.axisvalues.iter();
    let mut axis = |bit| {
        if mask & (1_u32 << bit) == 0_u32 {
            return 0.0;
        }
        values.next().map_or(0.0, |v| {
            f64::from(v.integral) + f64::from(v.frac) / 4294967296.0
        })
    };
    (axis(0), axis(1))
}

struct Escape(Rc<Desktop>);

impl Escape {
    fn new(desktop: Rc<Desktop>) -> Result<Self> {
        desktop
            .conn
            .grab_key(
                false,
                desktop.root,
                ModMask::ANY,
                desktop.escape,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )?
            .check()?;
        Ok(Self(desktop))
    }
}

impl Drop for Escape {
    fn drop(&mut self) {
        let desktop = &self.0;
        let _ = desktop
            .conn
            .ungrab_key(desktop.escape, desktop.root, ModMask::ANY);
        let _ = desktop.conn.flush();
    }
}

pub(super) struct Capture {
    desktop: Rc<Desktop>,
    _escape: Escape,
    pointer: u16,
    restore: (i16, i16),
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.desktop.conn.xfixes_show_cursor(self.desktop.root);
        let _ = self
            .desktop
            .conn
            .xinput_xi_ungrab_device(CURRENT_TIME, self.pointer);
        let _ = self.desktop.place(self.restore.0, self.restore.1);
    }
}

pub(super) struct RemotePointer {
    desktop: Rc<Desktop>,
    _escape: Escape,
    geometry: Geometry,
    side: Side,
    x: i16,
    y: i16,
    buttons: BTreeSet<u8>,
}

impl RemotePointer {
    pub fn enter(desktop: Rc<Desktop>, side: Side, position: u16) -> Result<Self> {
        let geometry = desktop.geometry();
        let x = geometry.edge(side);
        let y = geometry.position_y(position);
        let escape = Escape::new(desktop.clone())?;
        desktop.place(x, y)?;
        Ok(Self {
            desktop,
            _escape: escape,
            geometry,
            side,
            x,
            y,
            buttons: BTreeSet::new(),
        })
    }

    pub fn motion(&mut self, dx: i16, dy: i16) -> Result<Option<u16>> {
        let x = self.x.saturating_add(dx);
        self.y = self.y.saturating_add(dy).clamp(0, self.geometry.height - 1);
        // Keep drags on the receiving display until the user releases the button.
        if self.buttons.is_empty()
            && match self.side {
                Side::Left => x < 0,
                Side::Right => x >= self.geometry.width,
            }
        {
            return Ok(Some(self.geometry.normalize_y(self.y)));
        }
        self.x = x.clamp(0, self.geometry.width - 1);
        self.desktop.place(self.x, self.y)?;
        Ok(None)
    }

    pub fn button(&mut self, button: u8, down: bool) -> Result<()> {
        if down && !self.buttons.contains(&button) {
            self.desktop.button(button, true)?;
            self.buttons.insert(button);
        } else if !down && self.buttons.contains(&button) {
            self.desktop.button(button, false)?;
            self.buttons.remove(&button);
        }
        Ok(())
    }
}

impl Drop for RemotePointer {
    fn drop(&mut self) {
        for &button in &self.buttons {
            let _ = self.desktop.button(button, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_position_crosses_displays_with_different_sizes() {
        let local = Geometry::new(1920, 1080);
        let remote = Geometry::new(3840, 2160);
        assert_eq!(remote.position_y(local.normalize_y(0)), 0);
        assert_eq!(remote.position_y(local.normalize_y(1079)), 2159);
        assert!((remote.position_y(local.normalize_y(540)) - 1080).abs() <= 1);
    }

    #[test]
    #[ignore = "requires an X11 display"]
    fn receives_xinput_motion_and_releases_grabs_and_buttons() {
        let desktop = Rc::new(Desktop::open().unwrap());
        let observer = Desktop::open().unwrap();
        desktop.watch_motion(true).unwrap();
        desktop.place(100, 100).unwrap();
        let capture = desktop.capture().unwrap();
        observer
            .conn
            .xtest_fake_input(
                xproto::MOTION_NOTIFY_EVENT,
                1,
                CURRENT_TIME,
                observer.root,
                15,
                5,
                0,
            )
            .unwrap()
            .check()
            .unwrap();
        observer.button(4, true).unwrap();
        observer.button(4, false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed = (false, false, false);
        while Instant::now() < deadline {
            match desktop.next_event().unwrap() {
                Some(Event::XinputRawMotion(event)) => {
                    let (x, y) = motion(&event);
                    observed.0 |= x > 0.0 && y > 0.0;
                }
                Some(Event::XinputButtonPress(event)) if event.detail == 4 => observed.1 = true,
                Some(Event::XinputButtonRelease(event)) if event.detail == 4 => observed.2 = true,
                None => std::thread::sleep(Duration::from_millis(5)),
                _ => {}
            }
            if observed == (true, true, true) {
                break;
            }
        }
        assert_eq!(
            observed,
            (true, true, true),
            "motion and wheel events must reach the grab"
        );
        drop(capture);
        assert_eq!(desktop.pointer().unwrap(), (100, 100, false));
        drop(Rc::new(observer).capture().unwrap());

        let mut pointer = RemotePointer::enter(desktop.clone(), Side::Left, 32768).unwrap();
        assert_eq!(desktop.pointer().unwrap().0, 0);
        pointer.button(1, true).unwrap();
        assert!(desktop.pointer().unwrap().2);
        assert!(pointer.motion(-10, 0).unwrap().is_none());
        drop(pointer);
        assert!(!desktop.pointer().unwrap().2);
        let mut pointer = RemotePointer::enter(desktop, Side::Left, 32768).unwrap();
        assert!(pointer.motion(-10, 0).unwrap().is_some());
    }
}
