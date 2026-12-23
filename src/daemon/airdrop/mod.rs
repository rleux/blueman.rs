//! AirDrop's anonymous BLE sender trigger. Wire layout follows Owly's BLE-1–5:
//! https://github.com/t4t5/owly/blob/21171d8f9a08bfa2c625a1fa338e877a67913e54/docs/SPEC.md#2-trigger-layer-bluetooth-le
mod bluetooth;
mod discovery;
mod monitor;
mod progress;
mod radio;
mod sender;
mod session;
mod worker;

use super::*;
use std::io::Read;

const MANAGER: &str = "org.bluez.LEAdvertisingManager1";
const SECONDS: u16 = 60;
const XML: &str = r#"<node><interface name="org.bluez.LEAdvertisement1">
<method name="Release"/>
<property name="Type" type="s" access="read"/>
<property name="ManufacturerData" type="a{qv}" access="read"/>
<property name="MinInterval" type="u" access="read"/>
<property name="MaxInterval" type="u" access="read"/>
<property name="Timeout" type="q" access="read"/>
</interface></node>"#;

#[derive(Default)]
pub(super) struct AirDrop {
    current: RefCell<Option<Rc<Advertisement>>>,
    pub(super) session: RefCell<Option<Rc<session::Session>>>,
    pub(super) sender: RefCell<Option<Rc<RefCell<sender::Worker>>>>,
    pub(super) confirmation: RefCell<Option<gtk::MessageDialog>>,
    pub(super) chooser: RefCell<Option<gtk::FileChooserNative>>,
    pub(super) daemon_available: Cell<bool>,
    pub(super) availability_revision: Cell<u64>,
    pub(super) next: Cell<u64>,
    pub(super) monitor: RefCell<Option<Rc<monitor::Monitor>>>,
    companion: RefCell<Option<bluetooth::Listener>>,
    companion_waking: Cell<bool>,
    pub(super) auto_retry_after: Cell<Option<std::time::Instant>>,
    pub(super) error: RefCell<Option<String>>,
    pub(super) preparing: Cell<bool>,
    pub(super) setup_generation: Cell<u64>,
    pub(super) service_idle: RefCell<Option<glib::SourceId>>,
}

struct Advertisement {
    bus: gio::DBusConnection,
    owner: String,
    adapter: String,
    path: String,
    export: RefCell<Option<gio::RegistrationId>>,
    timer: RefCell<Option<glib::SourceId>>,
    registered: Cell<bool>,
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        if let Some(export) = self.export.take() {
            let _ = self.bus.unregister_object(export);
        }
    }
}

fn payload(tag: [u8; 3]) -> [u8; 20] {
    // Apple company ID is supplied separately. Zero contact hashes target Everyone mode.
    let mut data = [0; 20];
    data[..3].copy_from_slice(&[0x05, 0x12, 0x40]);
    data[3..6].copy_from_slice(&tag);
    data[10] = 0x03;
    data
}

fn advert_property(name: &str, data: &[u8; 20]) -> glib::Variant {
    match name {
        "Type" => "peripheral".to_variant(),
        "ManufacturerData" => {
            HashMap::from([(0x004c_u16, data.to_vec().to_variant())]).to_variant()
        }
        "MinInterval" | "MaxInterval" => 100_u32.to_variant(),
        "Timeout" => SECONDS.to_variant(),
        _ => ().to_variant(),
    }
}

impl Advertisement {
    async fn unregister(&self) -> Result<()> {
        self.bus
            .call_future(
                Some(&self.owner),
                &self.adapter,
                MANAGER,
                "UnregisterAdvertisement",
                Some(&(object_path(&self.path)?,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                5000,
            )
            .await?;
        Ok(())
    }
}

impl App {
    pub(super) fn airdrop_adapter(&self) -> Option<String> {
        self.adapters().into_iter().find_map(|(path, props)| {
            (get::<bool>(&props, "Powered") && self.properties(&path, MANAGER).is_some())
                .then_some(path)
        })
    }

    fn airdrop_valid(&self, advert: &Advertisement) -> bool {
        self.enabled("AirDrop")
            && *self.bluez_owner.borrow() == advert.owner
            && self
                .properties(&advert.adapter, ADAPTER)
                .is_some_and(|props| get::<bool>(&props, "Powered"))
            && self.properties(&advert.adapter, MANAGER).is_some()
    }

    fn airdrop_current(&self, advert: &Advertisement) -> bool {
        self.airdrop
            .current
            .borrow()
            .as_ref()
            .is_some_and(|current| current.path == advert.path)
    }

    pub(super) fn cancel_airdrop(&self) {
        let advert = self.airdrop.current.borrow_mut().take();
        if let Some(advert) = advert {
            if let Some(timer) = advert.timer.borrow_mut().take() {
                timer.remove();
            }
            self.unregister_airdrop(advert);
        }
    }

    fn unregister_airdrop(&self, advert: Rc<Advertisement>) {
        spawn(async move {
            if let Err(error) = advert.unregister().await {
                let message = error.to_string();
                if ![
                    "DoesNotExist",
                    "NameHasNoOwner",
                    "ServiceUnknown",
                    "UnknownObject",
                ]
                .iter()
                .any(|name| message.contains(name))
                {
                    with_app(|app| {
                        // Do not replace a newer session's status with an old cleanup failure.
                        if app.airdrop.current.borrow().is_none() {
                            *app.airdrop.error.borrow_mut() = Some(format!(
                                "Could not stop advertising: {message}. BlueZ's 60-second timeout still applies."
                            ));
                            app.refresh();
                        }
                    });
                }
            }
            Ok(())
        });
    }

    pub(super) fn update_airdrop(self: &Rc<Self>) {
        self.update_airdrop_monitor();
        self.update_airdrop_companion();
        if !self.enabled("AirDrop") {
            self.end_airdrop_session();
        }
        let invalid = self
            .airdrop
            .current
            .borrow()
            .as_ref()
            .is_some_and(|advert| !self.airdrop_valid(advert));
        if invalid {
            self.cancel_airdrop();
        }
    }

    pub(super) fn begin_airdrop(self: &Rc<Self>) -> Result<()> {
        if !self.enabled("AirDrop") {
            return Err("AirDrop is disabled".into());
        }
        let owner = self.bluez_owner.borrow().clone();
        if owner.is_empty() {
            return Err("Bluetooth service is unavailable".into());
        }
        let adapter = self
            .airdrop_adapter()
            .ok_or("No powered Bluetooth adapter supports LE advertising")?;
        let mut tag = [0; 3];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut tag)?;
        let data = payload(tag);
        let id = self.airdrop.next.get().wrapping_add(1);
        self.airdrop.next.set(id);
        let path = format!("/org/blueman/airdrop/advert{id}");
        let advert = Rc::new(Advertisement {
            bus: self.system.clone(),
            owner: owner.clone(),
            adapter,
            path,
            export: RefCell::new(None),
            timer: RefCell::new(None),
            registered: Cell::new(false),
        });
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        let export = self.system.register_object(
            &advert.path,
            &node.interfaces()[0],
            move |_, sender, path, _, method, _, invocation| {
                if sender != owner || method != "Release" {
                    invocation.return_dbus_error(
                        "org.bluez.Error.Rejected",
                        "Only BlueZ may release this advertisement",
                    );
                    return;
                }
                with_app(|app| {
                    let current = app
                        .airdrop
                        .current
                        .borrow()
                        .as_ref()
                        .is_some_and(|current| current.path == path && current.owner == sender);
                    if current {
                        // Release means BlueZ already removed this advertisement.
                        app.airdrop.current.borrow_mut().take();
                        app.refresh();
                    }
                });
                invocation.return_value(Some(&().to_variant()));
            },
            move |_, _, _, _, property| advert_property(property, &data),
            |_, _, _, _, _, _| false,
        )?;
        *advert.export.borrow_mut() = Some(export);
        *self.airdrop.current.borrow_mut() = Some(advert.clone());
        let timer_path = advert.path.clone();
        *advert.timer.borrow_mut() = Some(glib::timeout_add_seconds_local_once(
            u32::from(SECONDS),
            move || {
                with_app(|app| {
                    let current = app.airdrop.current.borrow().clone();
                    if let Some(current) = current.filter(|current| current.path == timer_path) {
                        current.timer.borrow_mut().take();
                        app.cancel_airdrop();
                        app.refresh();
                    }
                });
            },
        ));
        let app = self.clone();
        spawn(async move {
            let options = Properties::new();
            let result = advert
                .bus
                .call_future(
                    Some(&advert.owner),
                    &advert.adapter,
                    MANAGER,
                    "RegisterAdvertisement",
                    Some(&(object_path(&advert.path)?, options).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    10_000,
                )
                .await;
            match result {
                Ok(_) if app.airdrop_current(&advert) && app.airdrop_valid(&advert) => {
                    advert.registered.set(true);
                }
                result => {
                    if app.airdrop_current(&advert) {
                        app.airdrop.current.borrow_mut().take();
                        if let Err(error) = result {
                            *app.airdrop.error.borrow_mut() =
                                Some(format!("AirDrop advertising failed: {error}"));
                        }
                    }
                    // Cancellation can precede the registration reply. Always clean up again
                    // after it arrives, using this attempt's unique path and pinned BlueZ owner.
                    app.unregister_airdrop(advert);
                }
            }
            app.refresh();
            Ok(())
        });
        Ok(())
    }

    pub(super) fn stop_airdrop(&self) {
        self.airdrop.companion.borrow_mut().take();
        let advert = self.airdrop.current.borrow_mut().take();
        self.end_airdrop_session();
        if let Some(sender) = self.airdrop.sender.borrow().as_ref() {
            sender.borrow_mut().join();
        }
        if let Some(session) = self.airdrop.session.borrow().as_ref() {
            session.worker.borrow_mut().join();
        }
        if let Some(timer) = self.airdrop.service_idle.borrow_mut().take() {
            timer.remove();
        }
        let _ = self.system.call_sync(
            Some("org.blueman.AirDropRadio"),
            "/org/blueman/AirDropRadio",
            "org.blueman.AirDropRadio.Radio1",
            "ShutdownIfIdle",
            Some(&().to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            5000,
            None::<&gio::Cancellable>,
        );
        // Shutdown runs after the main loop; send cleanup synchronously before closing the bus.
        if let Some(advert) = advert {
            let _ = advert.bus.call_sync(
                Some(&advert.owner),
                &advert.adapter,
                MANAGER,
                "UnregisterAdvertisement",
                Some(
                    &(object_path(&advert.path).expect("exported advertisement path"),)
                        .to_variant(),
                ),
                None,
                gio::DBusCallFlags::NONE,
                1000,
                None::<&gio::Cancellable>,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_sender_has_the_exact_version_three_airdrop_tlv() {
        assert_eq!(
            payload([0xa1, 0xb2, 0xc3]),
            [5, 18, 0x40, 0xa1, 0xb2, 0xc3, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        let manufacturer = advert_property("ManufacturerData", &payload([1, 2, 3]));
        assert_eq!(manufacturer.type_().as_str(), "a{qv}");
        assert_eq!(
            manufacturer.get::<HashMap<u16, glib::Variant>>().unwrap()[&0x004c]
                .get::<Vec<u8>>()
                .unwrap(),
            payload([1, 2, 3])
        );
        assert_eq!(
            advert_property("Type", &[0; 20]).get::<String>().unwrap(),
            "peripheral"
        );
        assert_eq!(advert_property("Timeout", &[0; 20]).get::<u16>(), Some(60));
        assert_eq!(
            advert_property("MinInterval", &[0; 20]).get::<u32>(),
            Some(100)
        );
        assert_eq!(
            advert_property("MaxInterval", &[0; 20]).get::<u32>(),
            Some(100)
        );
    }
}
