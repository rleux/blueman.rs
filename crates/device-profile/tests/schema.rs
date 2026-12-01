use blueman_rs_profile::*;
use std::rc::Rc;

include!("../../../tests/fixtures/extension-profile.rs");

#[test]
fn device_fixture_uses_the_schema_without_daemon_or_gui_types() {
    let profile = fixture_profile();
    assert_eq!(profile.id, "fixture-headset");
    assert_eq!(profile.backend, Backend::Edifier(EdifierCodec::V1));
    assert!(profile.service("F00D0001-0000-4000-8000-000000000001"));
    assert!(!profile.service("f00d0002-0000-4000-8000-000000000001"));
    let focus = &profile.controls[0];
    assert_eq!(focus.id, "focus");
    assert_eq!(focus.expected.key, "game");
    assert!(focus.validate(&Value::Bool(true)).is_ok());
    assert_eq!(focus.validate(&Value::Number(1)), Err(InvalidValue));
    let level = &profile.controls[1];
    for value in [0, 5, 8] {
        assert!(level.validate(&Value::Number(value)).is_ok());
    }
    for value in [-1, 9] {
        assert_eq!(level.validate(&Value::Number(value)), Err(InvalidValue));
    }
    assert_eq!(InvalidValue.to_string(), "Invalid device setting value");
}
