//! One replaceable desktop notification per AirDrop operation.
use super::*;
use futures_lite::StreamExt;

enum Update {
    Progress(String, Option<(u64, Option<u64>)>),
    Complete {
        title: String,
        text: String,
        paths: Vec<std::path::PathBuf>,
    },
}

pub(in crate::daemon) struct Progress {
    updates: futures_channel::mpsc::UnboundedSender<Option<Update>>,
    pub canceled: Rc<Cell<bool>>,
    finished: bool,
}

fn body(text: &str, progress: Option<(u64, Option<u64>)>) -> (String, Option<i32>) {
    let text = glib::markup_escape_text(text);
    match progress {
        Some((bytes, Some(total))) if total > 0 => {
            let percent = ((u128::from(bytes.min(total)) * 100) / u128::from(total)) as i32;
            let filled = percent as usize * 16 / 100;
            (
                format!(
                    "{text}\n{}{} {percent}%\n{bytes} / {total} bytes",
                    "━".repeat(filled),
                    "─".repeat(16 - filled)
                ),
                Some(percent),
            )
        }
        Some((bytes, _)) => {
            let start = (bytes / 16384 % 16) as usize;
            let bar: String = (0..16)
                .map(|i| {
                    if (i + 16 - start) % 16 < 4 {
                        '━'
                    } else {
                        '─'
                    }
                })
                .collect();
            (
                format!("{text}\n{bar}\n{bytes} bytes transferred (total unknown)"),
                None,
            )
        }
        None => (text.to_string(), None),
    }
}

impl Progress {
    pub fn new(bus: &gio::DBusConnection, title: &str, cancel: impl Fn() + 'static) -> Self {
        let (updates, mut receiver) = futures_channel::mpsc::unbounded::<Option<Update>>();
        let id = Rc::new(Cell::new(0_u32));
        let dismissed = Rc::new(Cell::new(false));
        let canceled = Rc::new(Cell::new(false));
        let early_closed = Rc::new(RefCell::new(BTreeSet::new()));
        let completed = Rc::new(Cell::new(false));
        let paths = Rc::new(RefCell::new(Vec::<std::path::PathBuf>::new()));
        let action_completed = completed.clone();
        let action_paths = paths.clone();
        let action_id = id.clone();
        let action_dismissed = dismissed.clone();
        let action_canceled = canceled.clone();
        let action = bus.signal_subscribe(
            Some("org.freedesktop.Notifications"),
            Some("org.freedesktop.Notifications"),
            Some("ActionInvoked"),
            Some("/org/freedesktop/Notifications"),
            None,
            gio::DBusSignalFlags::NONE,
            move |bus, _, _, _, _, args| {
                let Some((notification, key)) = args.get::<(u32, String)>() else {
                    return;
                };
                if notification != action_id.get() || notification == 0 {
                    return;
                }
                if key == "default" && action_completed.get() {
                    if let Some(path) = action_paths.borrow().first().cloned() {
                        let bus = bus.clone();
                        spawn(async move {
                            let file = gio::File::for_path(&path);
                            if let Err(error) = call(
                                &bus,
                                "org.freedesktop.FileManager1",
                                "/org/freedesktop/FileManager1",
                                "org.freedesktop.FileManager1",
                                "ShowItems",
                                (vec![file.uri().to_string()], "").to_variant(),
                            )
                            .await
                            {
                                eprintln!("AirDrop could not select the file: {error}");
                                if let Some(parent) = file.parent() {
                                    gio::AppInfo::launch_default_for_uri(
                                        &parent.uri(),
                                        None::<&gio::AppLaunchContext>,
                                    )?;
                                }
                            }
                            Ok(())
                        });
                    }
                }
                if key == "cancel" && !action_completed.get() && !action_canceled.replace(true) {
                    cancel();
                }
                if key == "dismiss" || key == "cancel" || key == "default" {
                    action_dismissed.set(true);
                    let bus = bus.clone();
                    spawn(async move {
                        let _ = call(
                            &bus,
                            "org.freedesktop.Notifications",
                            "/org/freedesktop/Notifications",
                            "org.freedesktop.Notifications",
                            "CloseNotification",
                            (notification,).to_variant(),
                        )
                        .await;
                        Ok(())
                    });
                }
            },
        );
        let closed_id = id.clone();
        let closed_dismissed = dismissed.clone();
        let closed_early = early_closed.clone();
        let closed = bus.signal_subscribe(
            Some("org.freedesktop.Notifications"),
            Some("org.freedesktop.Notifications"),
            Some("NotificationClosed"),
            Some("/org/freedesktop/Notifications"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, args| {
                let Some((notification, _)) = args.get::<(u32, u32)>() else {
                    return;
                };
                if closed_id.get() == notification {
                    closed_dismissed.set(true);
                } else if closed_id.get() == 0 && closed_early.borrow().len() < 64 {
                    closed_early.borrow_mut().insert(notification);
                }
            },
        );
        let bus = bus.clone();
        let title = title.to_string();
        spawn(async move {
            let xfce_gauge = call(
                &bus,
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "GetServerInformation",
                ().to_variant(),
            )
            .await
            .ok()
            .and_then(|reply| reply.get::<(String, String, String, String)>())
            .is_some_and(|server| server.0 == "Xfce Notify Daemon");
            let mut last_update: Option<std::time::Instant> = None;
            'updates: while let Some(Some(mut update)) = receiver.next().await {
                if matches!(update, Update::Progress(..)) {
                    if let Some(last) = last_update {
                        let interval = std::time::Duration::from_millis(250);
                        if let Some(delay) = interval.checked_sub(last.elapsed()) {
                            glib::timeout_future(delay).await;
                        }
                    }
                }
                // Coalesce byte updates; notification servers can be slower than the network.
                while let Ok(next) = receiver.try_recv() {
                    match next {
                        Some(next) => update = next,
                        None => break 'updates,
                    }
                }
                let (notification_title, text, bytes, completion) = match update {
                    Update::Progress(text, bytes) => (title.clone(), text, bytes, false),
                    Update::Complete {
                        title,
                        text,
                        paths: files,
                    } => {
                        completed.set(true);
                        *paths.borrow_mut() = files;
                        if dismissed.replace(false) {
                            id.set(0);
                        }
                        (title, text, None, true)
                    }
                };
                if dismissed.get() {
                    continue;
                }
                let (body, percent) = body(&text, bytes);
                let actions = if completion {
                    if paths.borrow().is_empty() {
                        vec!["dismiss", "Dismiss"]
                    } else {
                        vec!["default", "Open folder", "dismiss", "Dismiss"]
                    }
                } else {
                    vec!["dismiss", "Dismiss", "cancel", "Cancel"]
                };
                let mut hints = HashMap::from([
                    ("transient", true.to_variant()),
                    ("suppress-sound", true.to_variant()),
                    ("action-icons", false.to_variant()),
                ]);
                // Xfce's native gauge hides the summary, body and action buttons.
                if let Some(percent) = percent.filter(|_| !xfce_gauge) {
                    hints.insert("value", percent.to_variant());
                }
                let reply = call(
                    &bus,
                    "org.freedesktop.Notifications",
                    "/org/freedesktop/Notifications",
                    "org.freedesktop.Notifications",
                    "Notify",
                    (
                        "blueman.rs",
                        id.get(),
                        "blueman-send-symbolic",
                        &notification_title,
                        body,
                        actions,
                        hints,
                        if completion { 15000_i32 } else { 0_i32 },
                    )
                        .to_variant(),
                )
                .await;
                let Ok(reply) = reply else {
                    break;
                };
                let Some((notification,)) = reply.get::<(u32,)>() else {
                    break;
                };
                id.set(notification);
                last_update = Some(std::time::Instant::now());
                if early_closed.borrow_mut().remove(&notification) {
                    dismissed.set(true);
                }
                if dismissed.get() {
                    let _ = call(
                        &bus,
                        "org.freedesktop.Notifications",
                        "/org/freedesktop/Notifications",
                        "org.freedesktop.Notifications",
                        "CloseNotification",
                        (notification,).to_variant(),
                    )
                    .await;
                }
                if completion {
                    futures_lite::future::race(
                        glib::timeout_future(std::time::Duration::from_secs(15)),
                        async {
                            while !dismissed.get() {
                                glib::timeout_future(std::time::Duration::from_millis(100)).await;
                            }
                        },
                    )
                    .await;
                    break;
                }
                glib::timeout_future(std::time::Duration::from_millis(200)).await;
            }
            bus.signal_unsubscribe(action);
            bus.signal_unsubscribe(closed);
            if id.get() != 0 {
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
        Self {
            updates,
            canceled,
            finished: false,
        }
    }

    pub fn complete(mut self, title: &str, text: &str, paths: Vec<std::path::PathBuf>) {
        self.finished = true;
        let _ = self.updates.unbounded_send(Some(Update::Complete {
            title: title.into(),
            text: text.into(),
            paths,
        }));
    }

    pub fn update(&self, text: &str, bytes: Option<(u64, Option<u64>)>) {
        let _ = self
            .updates
            .unbounded_send(Some(Update::Progress(text.to_string(), bytes)));
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.updates.unbounded_send(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::body;
    #[test]
    fn progress_is_escaped_bounded_and_honest_about_unknown_totals() {
        let (text, percent) = body("<phone>", Some((50, Some(100))));
        assert!(text.contains("&lt;phone&gt;") && text.contains("50%"));
        assert_eq!(percent, Some(50));
        assert_eq!(body("", Some((u64::MAX, Some(1)))).1, Some(100));
        assert_eq!(body("", Some((1, Some(0)))).1, None);
        assert!(body("", Some((25, None))).0.contains("total unknown"));
        assert!(!body("Preparing…", None).0.contains('%'));
    }
}
