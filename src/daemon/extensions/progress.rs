use super::super::*;
use std::time::Duration;

pub(crate) struct Progress {
    updates: futures_channel::mpsc::UnboundedSender<Option<i32>>,
}

impl Progress {
    pub fn new(bus: &gio::DBusConnection, name: &str, icon: &str) -> Self {
        use futures_lite::StreamExt;
        let (updates, mut receiver) = futures_channel::mpsc::unbounded::<Option<i32>>();
        let bus = bus.clone();
        let title = format!("Updating {name}");
        let icon = icon.to_string();
        let id = Rc::new(Cell::new(0_u32));
        let dismissed = Rc::new(Cell::new(false));
        let closed_before_reply = Rc::new(RefCell::new(BTreeSet::new()));
        let signal_id = id.clone();
        let signal_dismissed = dismissed.clone();
        let signal_closed = closed_before_reply.clone();
        let subscription = bus.signal_subscribe(
            Some("org.freedesktop.Notifications"),
            Some("org.freedesktop.Notifications"),
            Some("NotificationClosed"),
            Some("/org/freedesktop/Notifications"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, args| {
                let Some(closed_id) = args.child_value(0).get::<u32>() else {
                    return;
                };
                if signal_id.get() == 0 {
                    signal_closed.borrow_mut().insert(closed_id);
                    return;
                }
                if closed_id != signal_id.get() {
                    return;
                }
                signal_dismissed.set(true);
            },
        );
        spawn(async move {
            let mut available = true;
            let mut phase = 10_i32;
            let mut pulse = 0_usize;
            loop {
                let next =
                    futures_lite::future::race(async { Some(receiver.next().await) }, async {
                        glib::timeout_future(Duration::from_millis(800)).await;
                        None
                    })
                    .await;
                match next {
                    Some(Some(Some(value))) => {
                        phase = value;
                        pulse = 0;
                    }
                    Some(_) => break,
                    None => pulse = pulse.wrapping_add(1),
                }
                if !available || dismissed.get() {
                    continue;
                }
                let filled = (phase.clamp(0, 100) as usize * 12) / 100;
                let remaining = 12 - filled;
                let mut line = vec!['━'; filled];
                line.extend(std::iter::repeat_n('─', remaining));
                if pulse > 0 && remaining > 1 {
                    line[filled + (pulse - 1) % remaining] = '━';
                }
                let line: String = line.into_iter().collect();
                let hints = HashMap::from([
                    ("transient", true.to_variant()),
                    ("suppress-sound", true.to_variant()),
                ]);
                let parameters = (
                    "blueman.rs",
                    id.get(),
                    &icon,
                    &title,
                    line,
                    Vec::<&str>::new(),
                    hints,
                    0_i32,
                )
                    .to_variant();
                match call(
                    &bus,
                    "org.freedesktop.Notifications",
                    "/org/freedesktop/Notifications",
                    "org.freedesktop.Notifications",
                    "Notify",
                    parameters,
                )
                .await
                {
                    Ok(reply) => {
                        if let Some((notification_id,)) = reply.get::<(u32,)>() {
                            id.set(notification_id);
                            if closed_before_reply.borrow_mut().remove(&notification_id) {
                                dismissed.set(true);
                            }
                            if dismissed.get() {
                                let _ = call(
                                    &bus,
                                    "org.freedesktop.Notifications",
                                    "/org/freedesktop/Notifications",
                                    "org.freedesktop.Notifications",
                                    "CloseNotification",
                                    (notification_id,).to_variant(),
                                )
                                .await;
                            }
                        } else {
                            available = false;
                        }
                    }
                    Err(_) => available = false,
                }
            }
            bus.signal_unsubscribe(subscription);
            if id.get() != 0 && !dismissed.get() {
                let _ = call(
                    &bus,
                    "org.freedesktop.Notifications",
                    "/org/freedesktop/Notifications",
                    "org.freedesktop.Notifications",
                    "CloseNotification",
                    (id.get(),).to_variant(),
                )
                .await;
            }
            Ok(())
        });
        let progress = Self { updates };
        progress.stage(10);
        progress
    }

    pub fn stage(&self, value: i32) {
        let _ = self.updates.unbounded_send(Some(value));
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        let _ = self.updates.unbounded_send(None);
    }
}
