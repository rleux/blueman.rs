use super::super::edifier_protocol::{encode, reply, Decoder};
use super::*;
use futures_lite::future::block_on;

include!("../../../tests/fixtures/extension-profile.rs");

struct FixtureDatabase(std::path::PathBuf);
impl Drop for FixtureDatabase {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn compiled_runtime() -> (Extensions, FixtureDatabase) {
    use blueman_rs_profile::{binary::*, database::*};
    let database = blueman_rs_profilec::compile([(
        "fixture.kdl".into(),
        include_str!("../../../tests/fixtures/extension-profile.kdl").into(),
    )])
    .unwrap();
    assert_eq!(
        decode_profile(&database.profiles["fixture-headset"]).unwrap(),
        *fixture_profile()
    );
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "blueman-rs-runtime-fixture-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let generation = Publisher::lock(&path)
        .unwrap()
        .publish([0; 32], &database.index, &database.profiles)
        .unwrap();
    let runtime = Extensions {
        profiles: RefCell::new(catalogue::Catalogue::compiled(
            Store::open(generation).unwrap(),
        )),
        ..Extensions::new(vec![])
    };
    (runtime, FixtureDatabase(path))
}

#[test]
fn builtin_kdl_profiles_match_runtime_and_binary_format() {
    use blueman_rs_profile::binary::*;
    let database = blueman_rs_profilec::compile([
        (
            "airpods.kdl".into(),
            include_str!("../../../profiles/airpods.kdl").into(),
        ),
        (
            "w820.kdl".into(),
            include_str!("../../../profiles/edifier-w820nb.kdl").into(),
        ),
        (
            "w830.kdl".into(),
            include_str!("../../../profiles/edifier-w830nb.kdl").into(),
        ),
        (
            "m650.kdl".into(),
            include_str!("../../../profiles/logitech-m650.kdl").into(),
        ),
        (
            "pebble.kdl".into(),
            include_str!("../../../profiles/logitech-pebble.kdl").into(),
        ),
    ])
    .unwrap();
    let profiles = profiles::builtin_profiles();
    let index = DeviceIndex {
        entries: profiles
            .iter()
            .map(|p| IndexEntry::from_profile(p))
            .collect(),
    };
    assert_eq!(decode_index(&database.index).unwrap(), index);
    for profile in profiles {
        assert_eq!(
            decode_profile(&database.profiles[&profile.id]).unwrap(),
            *profile
        );
    }
}

const DEVICE: &str = "/org/bluez/hci0/dev_DE_AD_BE_EF_00_01";

struct WireDevice<'a> {
    state: &'a Session,
    focus: Cell<bool>,
    level: Cell<u8>,
    ignore_writes: Cell<bool>,
    decoder: RefCell<Decoder>,
    queries: RefCell<Vec<u8>>,
    writes: RefCell<Vec<Vec<u8>>>,
}

impl<'a> WireDevice<'a> {
    fn new(state: &'a Session) -> Self {
        Self {
            state,
            focus: Cell::new(false),
            level: Cell::new(5),
            ignore_writes: Cell::new(false),
            decoder: RefCell::new(Decoder::new(EdifierCodec::V1)),
            queries: RefCell::new(vec![]),
            writes: RefCell::new(vec![]),
        }
    }

    fn response(&self, payload: &[u8]) -> Updates {
        let mut wire = encode(EdifierCodec::V1, payload);
        wire[0] = 0xBB;
        let end = wire.len();
        let sum = u16::from_be_bytes([wire[end - 2], wire[end - 1]]).wrapping_add(0x11);
        wire[end - 2..].copy_from_slice(&sum.to_be_bytes());
        let mut decoder = self.decoder.borrow_mut();
        assert!(decoder.push(&wire[..1]).is_empty());
        let frames = decoder.push(&wire[1..]);
        assert_eq!(frames, vec![(0xBB, payload.to_vec())]);
        super::super::edifier::reply_values(&reply(EdifierCodec::V1, &frames[0].1).unwrap())
    }
}

impl DeviceIo for WireDevice<'_> {
    async fn query(&self, command: u8) -> Result<Updates> {
        self.queries.borrow_mut().push(command);
        let payload = match command {
            8 => vec![8, u8::from(self.focus.get())],
            5 => vec![5, self.level.get()],
            0xC6 => vec![0xC6, 2, 1, 0],
            0xC8 => vec![0xC8, 0xDE, 0xAD, 0xBE, 0xEF, 0, 1],
            _ => return Err("unexpected fixture query".into()),
        };
        let values = self.response(&payload);
        self.state.apply(&values);
        Ok(values)
    }

    async fn write(&self, payload: &[u8]) -> Result<()> {
        self.writes
            .borrow_mut()
            .push(encode(EdifierCodec::V1, payload));
        if !self.ignore_writes.get() {
            match payload {
                [9, value @ 0..=1] => self.focus.set(*value == 1),
                [6, value @ 0..=15] => self.level.set(*value),
                _ => return Err("unexpected fixture write".into()),
            }
        }
        Ok(())
    }

    async fn send(&self, payload: &[u8]) -> Result<()> {
        self.write(payload).await
    }
    fn expected_disconnect(&self) -> bool {
        false
    }
}

fn discover(runtime: &Extensions) -> Rc<Profile> {
    let properties = Properties::from([
        (
            "UUIDs".into(),
            vec!["f00d0001-0000-4000-8000-000000000001"].to_variant(),
        ),
        ("Alias".into(), "Profile fixture".to_variant()),
    ]);
    let matched = runtime.profile(&properties).unwrap();
    assert_eq!(matched.id, "fixture-headset");
    assert!(Rc::ptr_eq(
        &matched,
        &runtime
            .service("f00d0001-0000-4000-8000-000000000001")
            .unwrap()
    ));
    matched
}

fn refresh(state: &Session, io: &WireDevice<'_>) {
    block_on(state.queries(io, &state.profile.prepare)).unwrap();
    block_on(state.queries(io, &state.profile.refresh)).unwrap();
}

fn activate(state: &Session, io: &WireDevice<'_>, label: &str) -> Result<()> {
    let row = state
        .rows(DEVICE, state.busy.get())
        .into_iter()
        .find(|row| row.text.as_deref() == Some(label))
        .unwrap();
    assert!(row.sensitive, "fixture control {label} is disabled");
    let Action::Extension(device, Command::Set(control, value)) = row.action else {
        panic!("expected setting action")
    };
    assert_eq!(device, DEVICE);
    assert!(state.begin());
    let result = block_on(state.set(io, &control, &value));
    state.finish(result.as_ref().err().map(ToString::to_string));
    result
}

#[test]
fn fixture_device_controls_use_only_profile_data_and_existing_codecs() {
    let (runtime, _database) = compiled_runtime();
    let state = Session::new(discover(&runtime));
    let io = WireDevice::new(&state);
    assert!(!state.rows(DEVICE, false)[0].sensitive);
    refresh(&state, &io);
    assert_eq!(*io.queries.borrow(), [0xC8, 8, 5, 0xC6]);
    assert_eq!(state.text("address").as_deref(), Some("DE:AD:BE:EF:00:01"));
    let rows = state.rows(DEVICE, false);
    assert_eq!(rows[0].text.as_deref(), Some("Focus mode"));
    assert_eq!(rows[0].toggle_state, Some(false));
    assert!(rows
        .iter()
        .any(|row| row.text.as_deref() == Some("Alert level: 5/8")));
    assert!(rows
        .iter()
        .any(|row| row.text.as_deref() == Some("Fixture firmware: 02.01.00")));
    activate(&state, &io, "Focus mode").unwrap();
    assert!(io.focus.get());
    assert_eq!(io.writes.borrow()[0], [0xAA, 2, 9, 1, 0x20, 0xCF]);
    assert_eq!(state.status().as_deref(), Some("Focus active"));
    activate(&state, &io, "Alert louder").unwrap();
    assert_eq!(io.level.get(), 6);
    let writes = io.writes.borrow().len();
    assert!(block_on(state.set(&io, "alert-level", &Value::Number(9))).is_err());
    assert_eq!(
        io.writes.borrow().len(),
        writes,
        "invalid value reached the device"
    );
    io.ignore_writes.set(true);
    assert_eq!(
        activate(&state, &io, "Focus mode").unwrap_err().to_string(),
        "Fixture did not apply focus mode"
    );
    assert!(state.error.borrow().is_some());
}

#[test]
fn fixture_bindings_keep_mute_memory_query_invalidation_and_session_lifetimes() {
    let (runtime, _database) = compiled_runtime();
    let state = Rc::new(Session::new(discover(&runtime)));
    let io = WireDevice::new(&state);
    refresh(&state, &io);
    refresh(&state, &io);
    assert_eq!(*io.queries.borrow(), [0xC8, 8, 5, 0xC6, 5]);
    state.notified(0xF1);
    refresh(&state, &io);
    assert_eq!(&io.queries.borrow()[5..], [8, 5]);
    activate(&state, &io, "Silence alerts").unwrap();
    assert_eq!(io.level.get(), 0);
    activate(&state, &io, "Silence alerts").unwrap();
    assert_eq!(
        io.level.get(),
        5,
        "control ID must retain memory for its bound reply field"
    );
    io.level.set(12);
    refresh(&state, &io);
    activate(&state, &io, "Silence alerts").unwrap();
    activate(&state, &io, "Silence alerts").unwrap();
    assert_eq!(
        io.level.get(),
        5,
        "out-of-range readings must not replace the last valid restore value"
    );
    let reconnected = Session::new(discover(&runtime));
    reconnected.copy_cache(&state);
    assert!(Rc::ptr_eq(&state.profile, &reconnected.profile));
    assert!(reconnected.rows(DEVICE, false)[0].sensitive);
    let session_weak = Rc::downgrade(&state);
    drop(io);
    drop(state);
    assert!(session_weak.upgrade().is_none());
    let fresh = Session::new(discover(&runtime));
    assert!(
        !fresh.rows(DEVICE, false)[0].sensitive,
        "new session inherited another device's values"
    );
    assert_eq!(reconnected.number("prompt"), Some(5));
    let profile_weak = Rc::downgrade(&fresh.profile);
    drop(fresh);
    drop(reconnected);
    runtime.profiles.borrow().prune();
    assert!(
        profile_weak.upgrade().is_none(),
        "catalogue retained profile after last session was dropped"
    );
}
