mod aap;
mod activation;
mod ams;
mod ancs;
mod ancs_protocol;
mod catalogue;
mod controls;
mod gatt;
mod profiles;
mod progress;
mod reload;

#[cfg(test)]
mod fixture_tests;

pub(super) use controls::*;
pub(super) use gatt::GattSession;
pub(super) use progress::Progress;

use super::*;
pub(super) use blueman_rs_profile::*;

pub(super) struct Session {
    pub profile: Rc<Profile>,
    pub busy: Cell<bool>,
    pub error: RefCell<Option<String>>,
    cache: RefCell<Cache>,
}

impl Session {
    pub fn new(profile: Rc<Profile>) -> Self {
        Self {
            profile,
            busy: Cell::new(false),
            error: RefCell::new(None),
            cache: RefCell::new(Cache::default()),
        }
    }

    pub fn begin(&self) -> bool {
        if self.busy.replace(true) {
            return false;
        }
        self.error.borrow_mut().take();
        true
    }

    pub fn finish(&self, error: Option<String>) {
        *self.error.borrow_mut() = error;
        self.busy.set(false);
    }
}

pub struct Extensions {
    profiles: RefCell<catalogue::Catalogue>,
    reload: reload::Reload,
    activation: activation::Activation,
    aap: aap::Aap,
    ams: ams::Ams,
    ancs: ancs::Ancs,
    pub(super) edifier: edifier::Edifier,
    pub(super) logitech: logitech::Logitech,
}

impl Default for Extensions {
    fn default() -> Self {
        Self::new(profiles::builtin_profiles())
    }
}

impl Extensions {
    pub fn new(profiles: Vec<Rc<Profile>>) -> Self {
        Self {
            profiles: RefCell::new(catalogue::Catalogue::builtin(profiles)),
            reload: reload::Reload::default(),
            activation: activation::Activation::default(),
            aap: aap::Aap::default(),
            ams: ams::Ams::default(),
            ancs: ancs::Ancs::default(),
            edifier: edifier::Edifier::default(),
            logitech: logitech::Logitech::default(),
        }
    }

    pub fn startup(inspect: bool) -> Self {
        Self {
            profiles: RefCell::new(catalogue::load_startup(inspect)),
            reload: reload::Reload::default(),
            activation: activation::Activation::default(),
            aap: aap::Aap::default(),
            ams: ams::Ams::default(),
            ancs: ancs::Ancs::default(),
            edifier: edifier::Edifier::default(),
            logitech: logitech::Logitech::default(),
        }
    }

    pub fn profile(&self, props: &Properties) -> Option<Rc<Profile>> {
        self.profiles.borrow().profile(props)
    }

    pub fn service(&self, uuid: &str) -> Option<Rc<Profile>> {
        self.profiles.borrow().service(uuid)
    }

    pub fn has_service(&self, uuid: &str) -> bool {
        self.profiles.borrow().has_service(uuid)
    }

    pub fn profile_entry(&self, props: &Properties) -> Option<IndexEntry> {
        self.profiles.borrow().profile_entry(props).cloned()
    }
}

impl App {
    pub fn update_extensions(self: &Rc<Self>) {
        self.update_aap();
        self.update_ams();
        self.update_ancs();
        self.update_edifier();
        self.update_logitech();
        self.extensions.profiles.borrow().prune();
    }

    pub fn extension_value(
        self: &Rc<Self>,
        path: &str,
        interface: &str,
        changed: &Properties,
    ) -> bool {
        let ams_changed = self.ams_value(path, interface, changed);
        self.ancs_value(path, interface, changed);
        self.edifier_value(path, interface, changed) || ams_changed
    }

    pub fn extension_rows(&self) -> Vec<(String, Row)> {
        let mut rows = self.edifier_rows();
        rows.extend(self.aap_rows());
        rows.extend(self.logitech_rows());
        rows.extend(self.ams_rows());
        rows.extend(self.ancs_rows());
        rows
    }

    pub fn extension_battery(&self, path: &str, address: &str, regular: Option<u8>) -> Option<u8> {
        regular
            .into_iter()
            .chain(self.edifier_ble_battery(path, address))
            .chain(self.aap_battery(path))
            .min()
            .or_else(|| self.logitech_battery(path))
    }

    pub fn extension_tooltip(&self, address: &str) -> Option<String> {
        self.edifier_tooltip(address)
    }

    pub fn is_extension_control(&self, path: &str, props: &Properties) -> bool {
        self.is_edifier_control(path, props)
    }

    pub async fn extension_action(self: &Rc<Self>, device: &str, command: Command) -> Result<()> {
        let props = self
            .properties(device, DEVICE)
            .ok_or("unknown extension device")?;
        let profile = self
            .extensions
            .edifier
            .profile(device)
            .or_else(|| self.extensions.aap.profile(device))
            .or_else(|| self.extensions.logitech.profile(device))
            .or_else(|| self.extensions.profile(&props))
            .ok_or("unsupported extension device")?;
        if !self.enabled(&profile.plugin) {
            return Err("device extension is disabled".into());
        }
        match (profile.backend, command) {
            (Backend::Aap, command) => self.aap_command(device, command).await?,
            (Backend::Hidpp(_), Command::Refresh) => self.refresh_logitech(device),
            (Backend::Edifier(_), command) => self.edifier_command(device, command).await?,
            _ => return Err("unsupported extension command".into()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_match_identity_and_sessions_share_descriptions_not_state() {
        let runtime = Extensions::default();
        let props = Properties::from([("Modalias".into(), "usb:v046DpB02Ad0009".to_variant())]);
        let first = runtime.profile(&props).unwrap();
        let second = runtime.profile(&props).unwrap();
        assert_eq!(first.id, "logitech-m650");
        assert!(Rc::ptr_eq(&first, &second));
        let first = Session::new(first);
        let second = Session::new(second);
        assert!(first.begin());
        assert!(!first.begin());
        assert!(!second.busy.get());
        assert!(second.error.borrow().is_none());
        first.finish(Some("unavailable".into()));
        assert!(!first.busy.get());
        assert!(first.error.borrow().is_some());
        assert!(first.begin());
        assert!(first.error.borrow().is_none());
        assert!(runtime
            .service("48094503-1a48-11e9-ab14-d663bd873d93")
            .is_none());
        assert!(runtime.profile(&Properties::new()).is_none());
    }

    #[test]
    fn runtime_accepts_a_profile_independent_of_builtin_model_identity() {
        let profile = Rc::new(Profile {
            id: "test-headset".into(),
            name: "Test headphones".into(),
            plugin: "Edifier".into(),
            icon: "bluetooth".into(),
            backend: Backend::Edifier(EdifierCodec::V1),
            matching: Match::Gatt {
                service: "12345678-0000-0000-0000-000000000000".into(),
                notify: "test-notify".into(),
                write: "test-write".into(),
            },
            controls: vec![],
            menu: vec![],
            prepare: vec![],
            refresh: vec![],
            refresh_clear: vec![],
            refresh_retry: vec![],
            query_timeout: String::new(),
            query_timeout_ms: 3000,
            invalidate_on: vec![],
            power_off: None,
            hid_features: vec![],
            status: vec![],
        });
        let runtime = Extensions::new(vec![profile.clone()]);
        let props = Properties::from([(
            "UUIDs".into(),
            vec!["12345678-0000-0000-0000-000000000000"].to_variant(),
        )]);
        assert!(Rc::ptr_eq(&runtime.profile(&props).unwrap(), &profile));
        assert!(Rc::ptr_eq(
            &runtime
                .service("12345678-0000-0000-0000-000000000000")
                .unwrap(),
            &profile
        ));
        assert_eq!(runtime.profile(&props).unwrap().name, "Test headphones");
    }
}
