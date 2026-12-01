use super::*;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

const OBEX: &str = "org.bluez.obex";
const OBEX_PATH: &str = "/org/bluez/obex";
const AGENT_PATH: &str = "/org/bluez/obex/agent/blueman";
const TRANSFER: &str = "org.bluez.obex.Transfer1";
const SESSION: &str = "org.bluez.obex.Session1";
const XML: &str = r#"<node><interface name="org.bluez.obex.Agent1">
<method name="Release"/><method name="Cancel"/>
<method name="AuthorizePush"><arg type="o" direction="in"/><arg type="s" direction="out"/></method>
</interface></node>"#;

#[derive(Default)]
pub struct Transfers {
    owner: RefCell<String>,
    registered: Cell<bool>,
    pending: RefCell<Option<Pending>>,
    allowed: RefCell<HashMap<String, Instant>>,
    incoming: RefCell<HashMap<String, Incoming>>,
}

struct Incoming {
    source: PathBuf,
    sender: String,
    session: String,
}
struct Pending {
    invocation: gio::DBusMethodInvocation,
    dialog: gtk::MessageDialog,
    path: String,
    address: String,
    transfer: Incoming,
}

impl Transfers {
    pub fn cancel(&self) {
        let pending = self.pending.borrow_mut().take();
        if let Some(pending) = pending {
            pending
                .invocation
                .return_dbus_error("org.bluez.obex.Error.Canceled", "Transfer canceled");
            dismiss(&pending.dialog);
            if let Some(parent) = pending.transfer.source.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

fn filename(value: &str) -> Result<&str> {
    let mut components = Path::new(value).components();
    if value.is_empty()
        || value.contains('\0')
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
        || value.contains('/')
    {
        return Err("incoming filename must be a single normal path component".into());
    }
    Ok(value)
}

fn move_received(source: &Path, directory: &Path) -> Result<PathBuf> {
    let name = source.file_name().ok_or("incoming file has no filename")?;
    let mut source_file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)?;
    if !source_file.metadata()?.is_file() {
        return Err("incoming transfer is not a regular file".into());
    }
    for attempt in 0..100 {
        let name = if attempt == 0 {
            name.to_os_string()
        } else {
            let mut unique = std::ffi::OsString::from(format!("{}_", glib::uuid_string_random()));
            unique.push(name);
            unique
        };
        let destination = directory.join(name);
        match fs::hard_link(source, &destination) {
            Ok(()) => {
                fs::remove_file(source)?;
                if let Some(parent) = source.parent() {
                    let _ = fs::remove_dir(parent);
                }
                return Ok(destination);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {}
        }
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&destination)
        {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
            Ok(mut target) => {
                if let Err(error) =
                    std::io::copy(&mut source_file, &mut target).and_then(|_| target.sync_all())
                {
                    let _ = fs::remove_file(&destination);
                    return Err(error.into());
                }
                fs::remove_file(source)?;
                if let Some(parent) = source.parent() {
                    let _ = fs::remove_dir(parent);
                }
                return Ok(destination);
            }
        }
    }
    Err("could not choose a unique filename for incoming file".into())
}

impl App {
    pub fn cancel_incoming_request(&self) {
        if let Some(source) = self.timers.borrow_mut().remove("transfer-consent") {
            source.remove();
        }
        self.transfer.cancel();
    }

    pub fn watch_transfers(&self) -> Result<()> {
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        self.session.register_object(
            AGENT_PATH,
            &node.interfaces()[0],
            |_, sender, _, _, method, args, invocation| {
                with_app(|app| {
                    if *app.transfer.owner.borrow() != sender || !app.enabled("TransferService") {
                        invocation.return_dbus_error(
                            "org.bluez.obex.Error.Rejected",
                            "Only the active OBEX service may authorize transfers",
                        );
                        return;
                    }
                    match method {
                        "Release" | "Cancel" => {
                            app.cancel_incoming_request();
                            if method == "Release" {
                                app.transfer.registered.set(false);
                            }
                            invocation.return_value(Some(&().to_variant()));
                        }
                        "AuthorizePush" => {
                            let Some((path,)) = args.get::<(glib::variant::ObjectPath,)>() else {
                                invocation.return_dbus_error(
                                    "org.bluez.obex.Error.Rejected",
                                    "Invalid transfer path",
                                );
                                return;
                            };
                            spawn(async move {
                                if let Err(error) =
                                    app.authorize_push(path.as_str(), &invocation).await
                                {
                                    invocation.return_dbus_error(
                                        "org.bluez.obex.Error.Rejected",
                                        &error.to_string(),
                                    );
                                }
                                Ok(())
                            });
                        }
                        _ => invocation.return_dbus_error(
                            "org.bluez.obex.Error.Rejected",
                            "Unknown agent method",
                        ),
                    }
                })
            },
            |_, _, _, _, _| ().to_variant(),
            |_, _, _, _, _, _| false,
        )?;
        self.session.signal_subscribe(
            Some(OBEX),
            Some("org.freedesktop.DBus.Properties"),
            Some("PropertiesChanged"),
            None,
            Some(TRANSFER),
            gio::DBusSignalFlags::NONE,
            |_, sender, path, _, _, args| {
                with_app(|app| {
                    if *app.transfer.owner.borrow() != sender {
                        return;
                    }
                    if let Some((_, props, _)) = args.get::<(String, Properties, Vec<String>)>() {
                        match get::<String>(&props, "Status").as_str() {
                            "complete" => app.transfer_finished(path, true),
                            "error" => app.transfer_finished(path, false),
                            _ => {}
                        }
                    }
                })
            },
        );
        self.session.signal_subscribe(
            Some(OBEX),
            Some("org.freedesktop.DBus.ObjectManager"),
            Some("InterfacesRemoved"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            |_, sender, _, _, _, args| {
                with_app(|app| {
                    if *app.transfer.owner.borrow() != sender {
                        return;
                    }
                    if let Some((path, interfaces)) =
                        args.get::<(glib::variant::ObjectPath, Vec<String>)>()
                    {
                        if interfaces.iter().any(|interface| interface == TRANSFER) {
                            app.transfer_finished(path.as_str(), false);
                        }
                        if interfaces.iter().any(|interface| interface == SESSION) {
                            let transfers: Vec<_> = app
                                .transfer
                                .incoming
                                .borrow()
                                .iter()
                                .filter(|(_, transfer)| transfer.session == path.as_str())
                                .map(|(path, _)| path.clone())
                                .collect();
                            for path in transfers {
                                app.transfer_finished(&path, false);
                            }
                        }
                    }
                })
            },
        );
        gio::bus_watch_name_on_connection(
            &self.session,
            OBEX,
            gio::BusNameWatcherFlags::NONE,
            |_, _, owner| {
                let owner = owner.to_string();
                with_app(|app| {
                    *app.transfer.owner.borrow_mut() = owner;
                    spawn(async move { app.configure_transfer_agent().await });
                });
            },
            |_, _| {
                with_app(|app| {
                    app.transfer.owner.borrow_mut().clear();
                    app.transfer.registered.set(false);
                    app.cancel_incoming_request();
                    // Keep partial files on OBEX failure; never discard received user data.
                    let unfinished: Vec<_> = app
                        .transfer
                        .incoming
                        .borrow_mut()
                        .drain()
                        .map(|(_, transfer)| transfer.source)
                        .collect();
                    for path in unfinished {
                        app.notify(
                            "Transfer interrupted",
                            &format!("Partial file retained at {}", path.display()),
                            "dialog-warning",
                        );
                    }
                })
            },
        );
        Ok(())
    }

    pub async fn configure_transfer_agent(&self) -> Result<()> {
        if self.transfer.owner.borrow().is_empty() {
            return Ok(());
        }
        let enabled = self.enabled("TransferService");
        if enabled == self.transfer.registered.get() {
            return Ok(());
        }
        if !enabled {
            self.cancel_incoming_request();
        }
        call(
            &self.session,
            OBEX,
            OBEX_PATH,
            "org.bluez.obex.AgentManager1",
            if enabled {
                "RegisterAgent"
            } else {
                "UnregisterAgent"
            },
            (object_path(AGENT_PATH)?,).to_variant(),
        )
        .await?;
        self.transfer.registered.set(enabled);
        Ok(())
    }

    async fn obex_properties(&self, path: &str, interface: &str) -> Result<Properties> {
        let owner = self.transfer.owner.borrow().clone();
        let reply = call(
            &self.session,
            &owner,
            path,
            "org.freedesktop.DBus.Properties",
            "GetAll",
            (interface,).to_variant(),
        )
        .await?;
        reply
            .child_value(0)
            .get()
            .ok_or_else(|| "invalid OBEX properties".into())
    }

    async fn authorize_push(
        &self,
        path: &str,
        invocation: &gio::DBusMethodInvocation,
    ) -> Result<()> {
        if self.transfer.pending.borrow().is_some() {
            return Err("Another incoming transfer is waiting for confirmation".into());
        }
        let owner = self.transfer.owner.borrow().clone();
        let transfer = self.obex_properties(path, TRANSFER).await?;
        let session = transfer
            .get("Session")
            .and_then(|value| value.get::<glib::variant::ObjectPath>())
            .ok_or("transfer has no session")?;
        let session_props = self.obex_properties(session.as_str(), SESSION).await?;
        if *self.transfer.owner.borrow() != owner || !self.enabled("TransferService") {
            return Err("OBEX authorization was canceled".into());
        }
        if self.transfer.pending.borrow().is_some() {
            return Err("Another incoming transfer is waiting for confirmation".into());
        }
        let name: String = get(&transfer, "Name");
        filename(&name)?;
        let root = PathBuf::from(get::<String>(&session_props, "Root"));
        if !root.is_absolute() || !root.is_dir() {
            return Err("OBEX transfer root is not a directory".into());
        }
        let address: String = get(&session_props, "Destination");
        let source: String = get(&session_props, "Source");
        let device = self.find_device_on_adapter(&address, Some(&source));
        let trusted = device
            .as_ref()
            .is_some_and(|(_, props)| get::<bool>(props, "Trusted"));
        let sender = device
            .map(|(_, props)| get::<String>(&props, "Alias"))
            .unwrap_or_else(|| address.clone());
        let temporary = root.join(format!("blueman-rs-{}", glib::uuid_string_random()));
        fs::DirBuilder::new().mode(0o700).create(&temporary)?;
        let incoming = Incoming {
            source: temporary.join(&name),
            sender: sender.clone(),
            session: session.to_string(),
        };
        self.transfer
            .allowed
            .borrow_mut()
            .retain(|_, until| *until > Instant::now());
        let accepted = self.transfer.allowed.borrow().contains_key(&address)
            || (trusted && self.config("transfer").value("opp-accept", false));
        if accepted {
            invocation.clone().return_value(Some(
                &(incoming.source.to_string_lossy().as_ref(),).to_variant(),
            ));
            self.transfer
                .incoming
                .borrow_mut()
                .insert(path.into(), incoming);
            return Ok(());
        }
        let dialog = gtk::MessageDialog::builder()
            .text("Incoming file over Bluetooth")
            .secondary_text(format!("Accept {name} from {sender}?"))
            .message_type(gtk::MessageType::Question)
            .build();
        dialog.add_buttons(&[
            ("Reject", gtk::ResponseType::Reject),
            ("Accept", gtk::ResponseType::Accept),
        ]);
        dialog.set_default_response(gtk::ResponseType::Reject);
        dialog.connect_response(|_, response| {
            with_app(|app| {
                let pending = app.transfer.pending.borrow_mut().take();
                let Some(pending) = pending else {
                    return;
                };
                if let Some(timeout) = app.timers.borrow_mut().remove("transfer-consent") {
                    timeout.remove();
                }
                if response == gtk::ResponseType::Accept {
                    pending.invocation.return_value(Some(
                        &(pending.transfer.source.to_string_lossy().as_ref(),).to_variant(),
                    ));
                    app.transfer
                        .allowed
                        .borrow_mut()
                        .insert(pending.address, Instant::now() + Duration::from_secs(60));
                    app.transfer
                        .incoming
                        .borrow_mut()
                        .insert(pending.path, pending.transfer);
                } else {
                    pending.invocation.return_dbus_error(
                        "org.bluez.obex.Error.Rejected",
                        "Incoming file rejected",
                    );
                    if let Some(parent) = pending.transfer.source.parent() {
                        let _ = fs::remove_dir(parent);
                    }
                }
                dismiss(&pending.dialog);
            })
        });
        *self.transfer.pending.borrow_mut() = Some(Pending {
            invocation: invocation.clone(),
            dialog: dialog.clone(),
            path: path.into(),
            address,
            transfer: incoming,
        });
        let timeout = glib::timeout_add_seconds_local_once(30, || {
            with_app(|app| {
                app.timers.borrow_mut().remove("transfer-consent");
                app.transfer.cancel();
            })
        });
        self.timers.borrow_mut().insert("transfer-consent", timeout);
        dialog.show();
        dialog.present();
        Ok(())
    }

    fn share_directory(&self) -> PathBuf {
        let config = self.config("transfer").value("shared-path", String::new());
        if !config.is_empty() && Path::new(&config).is_dir() {
            return config.into();
        }
        glib::user_special_dir(glib::UserDirectory::Downloads)
            .filter(|path| path.is_dir())
            .unwrap_or_else(glib::home_dir)
    }

    fn transfer_finished(self: &Rc<Self>, path: &str, success: bool) {
        let Some(transfer) = self.transfer.incoming.borrow_mut().remove(path) else {
            return;
        };
        if success {
            let app = self.clone();
            let directory = self.share_directory();
            spawn(async move {
                let source = transfer.source.clone();
                let result = gio::spawn_blocking(move || {
                    move_received(&source, &directory).map_err(|error| error.to_string())
                })
                .await
                .map_err(|_| "file delivery worker panicked")?;
                match result {
                    Ok(path) => app.notify(
                        "File received",
                        &format!("{} from {}", path.display(), transfer.sender),
                        "blueman",
                    ),
                    Err(error) => app.notify(
                        "Could not move incoming file",
                        &format!("{error}. File retained at {}", transfer.source.display()),
                        "dialog-error",
                    ),
                }
                Ok(())
            });
        } else {
            self.notify(
                "Transfer failed",
                &format!("Partial file retained at {}", transfer.source.display()),
                "dialog-error",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incoming_paths_cannot_escape_transfer_root() {
        for invalid in [
            "",
            ".",
            "..",
            "../escape",
            "/absolute",
            "dir/file",
            "file/",
            "nul\0name",
        ] {
            assert!(filename(invalid).is_err(), "{invalid:?}");
        }
        assert_eq!(filename("photo.jpg").unwrap(), "photo.jpg");
    }
    #[test]
    fn received_file_never_overwrites_existing_file() {
        let root =
            std::env::temp_dir().join(format!("blueman-test-{}", glib::uuid_string_random()));
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();
        let source = staging.join("file");
        fs::write(&source, b"new").unwrap();
        fs::write(root.join("file"), b"old").unwrap();
        let received = move_received(&source, &root).unwrap();
        assert_ne!(received, root.join("file"));
        assert_eq!(fs::read(root.join("file")).unwrap(), b"old");
        assert_eq!(fs::read(received).unwrap(), b"new");
        fs::remove_dir_all(root).unwrap();
    }
}
