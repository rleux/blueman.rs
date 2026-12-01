// Synthetic device using an existing codec; this file supplies data only.
fn fixture_profile() -> Rc<Profile> {
    let expected = |key: &str| Expected {
        key: key.into(),
        source: Source::Requested,
        early_by: 0,
        min_actual: None,
        unknown_error: None,
    };
    let setter = |command| {
        vec![Write {
            when: None,
            bytes: vec![
                Byte::Literal(command),
                Byte::Value {
                    source: Source::Requested,
                    add: 0,
                },
            ],
            also: vec![],
            expected: None,
        }]
    };
    let readback = || Readback {
        delay_ms: 0,
        ..Readback::default()
    };
    Rc::new(Profile {
        id: "fixture-headset".into(),
        name: "Profile fixture".into(),
        plugin: "Edifier".into(),
        icon: "audio-headphones-symbolic".into(),
        backend: Backend::Edifier(EdifierCodec::V1),
        matching: Match::Gatt {
            service: "f00d0001-0000-4000-8000-000000000001".into(),
            notify: "f00d0002-0000-4000-8000-000000000001".into(),
            write: "f00d0003-0000-4000-8000-000000000001".into(),
        },
        controls: vec![
            Control {
                id: "focus".into(),
                label: "Focus mode".into(),
                icon: "audio-headphones-symbolic".into(),
                kind: Kind::Bool,
                getter: 8,
                writes: setter(9),
                expected: expected("game"),
                readback: readback(),
                unavailable: None,
                remember_nonzero: None,
                failure: "Fixture did not apply focus mode".into(),
            },
            Control {
                id: "alert-level".into(),
                label: "Alert level".into(),
                icon: "audio-volume-low-symbolic".into(),
                kind: Kind::Number { min: 0, max: 8 },
                getter: 5,
                writes: setter(6),
                expected: expected("prompt"),
                readback: readback(),
                unavailable: None,
                remember_nonzero: Some(3),
                failure: "Fixture did not apply alert level".into(),
            },
        ],
        menu: vec![
            MenuItem::Toggle {
                control: "focus".into(),
                tooltip: None,
                unknown_tip: None,
            },
            MenuItem::Stepper {
                control: "alert-level".into(),
                format: Format::Fraction(8),
                unknown: "unknown".into(),
                decrease: "Alert quieter".into(),
                increase: "Alert louder".into(),
                tooltip: None,
            },
            MenuItem::Mute {
                control: "alert-level".into(),
                label: "Silence alerts".into(),
                icon: "audio-volume-muted-symbolic".into(),
                muted_tip: "Restore level {restore}".into(),
                unmuted_tip: "Set alert level to zero".into(),
            },
            MenuItem::Info {
                key: "firmware".into(),
                label: "Fixture firmware".into(),
                format: Format::Version,
                unknown: "unknown".into(),
                optional: false,
                icon: "dialog-information-symbolic".into(),
                tooltip: None,
            },
            MenuItem::Action {
                label: "Read fixture".into(),
                icon: "view-refresh-symbolic".into(),
                command: Command::Refresh,
                tooltip: None,
            },
        ],
        prepare: vec![Query {
            command: 0xC8,
            cache: QueryCache::Missing("address".into()),
            delay_ms: 0,
            after_ms: 0,
            optional_timeout: false,
        }],
        refresh: vec![
            Query {
                command: 8,
                cache: QueryCache::Once,
                delay_ms: 0,
                after_ms: 0,
                optional_timeout: false,
            },
            Query {
                command: 5,
                cache: QueryCache::Always,
                delay_ms: 0,
                after_ms: 0,
                optional_timeout: false,
            },
            Query {
                command: 0xC6,
                cache: QueryCache::Missing("firmware".into()),
                delay_ms: 0,
                after_ms: 0,
                optional_timeout: false,
            },
        ],
        refresh_clear: vec![],
        refresh_retry: vec![8],
        query_timeout: "Fixture query timed out".into(),
        query_timeout_ms: 100,
        invalidate_on: vec![(0xF1, 8)],
        power_off: None,
        hid_features: vec![],
        status: vec![StatusItem::Enabled {
            key: "game".into(),
            label: "Focus active".into(),
        }],
    })
}
