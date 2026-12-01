use super::*;

pub(super) fn builtin_profiles() -> Vec<Rc<Profile>> {
    [
        (
            "airpods",
            "AirPods",
            "AirPods",
            "audio-headphones-symbolic",
            Backend::Aap,
            Match::Sdp {
                service: aap::UUID.into(),
                models: vec![],
            },
        ),
        (
            "edifier-w820nb",
            "Edifier W820NB",
            "Edifier",
            "audio-headphones-symbolic",
            Backend::Edifier(EdifierCodec::V1),
            edifier_service("48093801-1a48-11e9-ab14-d663bd873d93"),
        ),
        (
            "edifier-w830nb",
            "Edifier W830NB",
            "Edifier",
            "audio-headphones-symbolic",
            Backend::Edifier(EdifierCodec::V2),
            edifier_service("4809e001-1a48-11e9-ab14-d663bd873d93"),
        ),
        (
            "logitech-m650",
            "Logitech M650",
            "Logitech",
            "input-mouse-symbolic",
            Backend::Hidpp(0xB02A),
            Match::Modalias("USB:V046DPB02A".into()),
        ),
        (
            "logitech-pebble",
            "Logitech Pebble",
            "Logitech",
            "input-mouse-symbolic",
            Backend::Hidpp(0xB021),
            Match::Modalias("USB:V046DPB021".into()),
        ),
    ]
    .into_iter()
    .map(|(id, name, plugin, icon, backend, matching)| {
        let mut profile = Profile {
            id: id.into(),
            name: name.into(),
            plugin: plugin.into(),
            icon: icon.into(),
            backend,
            matching,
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
        };
        match backend {
            Backend::Edifier(model) => edifier_controls(&mut profile, model),
            Backend::Aap => {
                profile.menu = vec![
                    MenuItem::Details {
                        key: "details".into(),
                        loading: "Connecting AirPods…".into(),
                        unavailable: "Waiting for AirPods status".into(),
                    },
                    MenuItem::Action {
                        label: "Reconnect AirPods controls".into(),
                        icon: "view-refresh-symbolic".into(),
                        command: Command::Refresh,
                        tooltip: None,
                    },
                ];
            }
            Backend::Hidpp(_) => {
                profile.hid_features = vec![0x2201, 3, 0x1B04, 0x2130, 0x1004];
                profile.menu = vec![
                    MenuItem::Details {
                        key: "details".into(),
                        loading: "Reading mouse settings…".into(),
                        unavailable: "Mouse settings unavailable".into(),
                    },
                    MenuItem::Separator,
                    refresh_action(),
                ];
            }
        }
        Rc::new(profile)
    })
    .collect()
}

fn expected(key: &str, source: Source) -> Expected {
    Expected {
        key: key.into(),
        source,
        early_by: 0,
        min_actual: None,
        unknown_error: None,
    }
}

fn literal(bytes: &[u8]) -> Vec<Byte> {
    bytes.iter().copied().map(Byte::Literal).collect()
}

fn parameter(source: Source, add: i32) -> Byte {
    Byte::Value { source, add }
}

fn write(bytes: Vec<Byte>) -> Write {
    Write {
        when: None,
        bytes,
        also: vec![],
        expected: None,
    }
}

fn control(
    id: &str,
    label: &str,
    icon: &str,
    kind: Kind,
    getter: u8,
    writes: Vec<Write>,
    failure: &str,
) -> Control {
    Control {
        id: id.into(),
        label: label.into(),
        icon: icon.into(),
        kind,
        getter,
        writes,
        expected: expected(id, Source::Requested),
        readback: Readback::default(),
        unavailable: None,
        remember_nonzero: None,
        failure: format!("Headphones did not apply {failure}"),
    }
}

fn refresh_action() -> MenuItem {
    MenuItem::Action {
        label: "Refresh status".into(),
        icon: "view-refresh-symbolic".into(),
        command: Command::Refresh,
        tooltip: None,
    }
}

fn query(command: u8, cache: QueryCache, delay_ms: u64) -> Query {
    Query {
        command,
        cache,
        delay_ms,
        after_ms: 0,
        optional_timeout: false,
    }
}

fn edifier_controls(profile: &mut Profile, model: EdifierCodec) {
    let v2 = model == EdifierCodec::V2;
    let ambient = if v2 { 4 } else { 3 };
    let modes = if v2 { [1, 4, 5] } else { [2, 3, 1] };
    let choices: Vec<_> = modes
        .into_iter()
        .zip(["Noise cancellation", "Ambient sound", "Normal"])
        .map(|(value, name)| (value, name.into()))
        .collect();
    let mut prefix = vec![0xC1];
    if v2 {
        prefix.push(16);
    }
    let mut noise_bytes = literal(&prefix);
    noise_bytes.push(parameter(Source::Requested, 0));
    let mut noise_writes = vec![];
    if v2 {
        let strength = Source::Cached {
            key: "ambient".into(),
            default: Value::Number(0),
        };
        let mut bytes = literal(&[0xC1, 16, 4]);
        bytes.push(parameter(strength.clone(), 6));
        let mut case = write(bytes);
        case.when = Some(Value::Number(4));
        case.also.push(expected("ambient", strength));
        noise_writes.push(case);
    }
    noise_writes.push(write(noise_bytes));
    let mut noise = control(
        "noise",
        "Noise mode",
        "audio-headphones-symbolic",
        Kind::Choice(choices.clone()),
        0xCC,
        noise_writes,
        "the noise mode",
    );
    let mut game_writes = vec![];
    if v2 {
        let mut on = write(literal(&[9, 1, 6]));
        on.when = Some(Value::Bool(true));
        game_writes.push(on);
    }
    game_writes.push(write(vec![
        Byte::Literal(9),
        parameter(Source::Requested, 0),
    ]));
    let mut game = control(
        "game",
        "Game mode",
        "input-gaming-symbolic",
        Kind::Bool,
        8,
        game_writes,
        if v2 {
            "the sound effect"
        } else {
            "gaming mode"
        },
    );
    let mut ambient_bytes = literal(&prefix);
    ambient_bytes.push(Byte::Literal(ambient));
    ambient_bytes.push(parameter(Source::Requested, 6));
    let mut ambient_write = write(ambient_bytes);
    ambient_write.also.push(expected(
        "noise",
        Source::Fixed(Value::Number(ambient.into())),
    ));
    let mut strength = control(
        "ambient",
        "Ambient strength",
        "audio-volume-high-symbolic",
        Kind::Number { min: -3, max: 3 },
        0xCC,
        vec![ambient_write],
        "ambient strength",
    );
    if v2 {
        for spec in [&mut noise, &mut game] {
            spec.readback.settle_ms = 3000;
            spec.readback.settle_when = vec![expected(&spec.id, Source::Requested)];
        }
        game.readback.retries = 4;
        strength.readback.settle_ms = 3000;
        strength.readback.settle_when = vec![expected("noise", Source::Fixed(Value::Number(4)))];
    }
    let mut prompt = control(
        "prompt",
        "Prompt volume",
        "audio-volume-low-symbolic",
        Kind::Number { min: 0, max: 15 },
        5,
        vec![write(vec![
            Byte::Literal(6),
            parameter(Source::Requested, 0),
        ])],
        "prompt volume",
    );
    prompt.remember_nonzero = Some(1);
    let mut off = write(literal(&[0xD2]));
    off.when = Some(Value::Number(0));
    off.expected = Some(expected("sleep", Source::Requested));
    let mut sleep = control(
        "sleep",
        "Sleep timer",
        "alarm-symbolic",
        Kind::Number { min: 0, max: 180 },
        0xD3,
        vec![
            off,
            write(vec![
                Byte::Literal(0xD1),
                Byte::Literal(0),
                parameter(Source::Requested, 0),
            ]),
        ],
        "the sleep timer",
    );
    sleep.expected.early_by = 1;
    sleep.expected.min_actual = Some(1);
    sleep.expected.unknown_error =
        Some("Headphones did not report the sleep duration; the timer may be active".into());
    let mut idle = control(
        "idle",
        "Idle power-off after 30 min",
        "system-suspend-symbolic",
        Kind::Bool,
        0xD7,
        vec![write(vec![
            Byte::Literal(0xD6),
            parameter(Source::Requested, 0),
        ])],
        "idle power-off",
    );
    idle.unavailable = Some("The headphones have not reported idle power-off support".into());
    profile.controls = vec![noise, game, strength, prompt, sleep, idle];
    profile.prepare = vec![Query {
        after_ms: 150,
        ..query(0xC8, QueryCache::Missing("address".into()), 0)
    }];
    profile.refresh = vec![
        query(0xCC, QueryCache::Always, 0),
        query(8, QueryCache::Always, 150),
        query(5, QueryCache::Always, 150),
        query(0xC6, QueryCache::Missing("firmware".into()), 150),
        query(0xD0, QueryCache::Always, 150),
        query(0xD3, QueryCache::Always, 150),
    ];
    if v2 {
        profile
            .refresh
            .push(query(0x43, QueryCache::Missing("equalizer".into()), 150));
    }
    profile.refresh.push(Query {
        optional_timeout: true,
        ..query(0xD7, QueryCache::Once, 150)
    });
    profile.refresh_clear = vec!["equalizer".into()];
    profile.refresh_retry = vec![0xD7];
    profile.query_timeout = "Edifier did not answer the status query".into();
    profile.invalidate_on = vec![(0xD6, 0xD7), (0xD7, 0xD7)];
    profile.power_off = Some(PowerOff {
        bytes: vec![0xCE],
        disconnect_grace_ms: 250,
    });
    profile.status = vec![
        StatusItem::Choice("noise".into()),
        StatusItem::Enabled {
            key: "game".into(),
            label: "Game mode".into(),
        },
    ];
    profile.menu = vec![
        MenuItem::Choices { control: "noise".into(), options: choices, tooltip: None,
            unknown_tip: v2.then(|| (4, "ambient".into(), "Selects Ambient sound at neutral strength until a stored strength has been reported.".into())) },
        MenuItem::Separator,
        MenuItem::Toggle { control: "game".into(), unknown_tip: None,
            tooltip: v2.then(|| "Toggles the verified additional sound profile. Other device profiles are not controlled here.".into()) },
        MenuItem::Separator,
        MenuItem::Stepper { control: "ambient".into(), format: Format::Signed,
            unknown: if v2 { "select Ambient sound" } else { "unknown" }.into(), decrease: "Ambient weaker".into(), increase: "Ambient stronger".into(),
            tooltip: Some("Changing strength enables Ambient sound mode.".into()) },
        MenuItem::Separator,
        MenuItem::Stepper { control: "prompt".into(), format: Format::Fraction(15), unknown: "unknown".into(), decrease: "Prompts quieter".into(), increase: "Prompts louder".into(), tooltip: None },
        MenuItem::Mute { control: "prompt".into(), label: "Mute prompts".into(), icon: "audio-volume-muted-symbolic".into(),
            muted_tip: "Unmute restores prompt volume to {restore}/15.".into(), unmuted_tip: "Set prompt volume to zero.".into() },
        MenuItem::Separator,
        MenuItem::Info { key: "firmware".into(), label: "Firmware".into(), format: Format::Version, unknown: "unknown".into(), optional: false, icon: "dialog-information-symbolic".into(), tooltip: None },
        MenuItem::Info { key: "equalizer".into(), label: "Custom EQ".into(), format: Format::Frequencies, unknown: String::new(), optional: true, icon: "multimedia-equalizer-symbolic".into(), tooltip: None },
        MenuItem::Separator,
        MenuItem::Info { key: "sleep".into(), label: "Sleep timer".into(), format: Format::Timer, unknown: "unavailable".into(), optional: false, icon: "alarm-symbolic".into(),
            tooltip: Some("Last device report; this is not a live countdown.".into()) },
        MenuItem::Choices { control: "sleep".into(), options: [0,15,30,60,120].into_iter().map(|minutes| (minutes,
            if minutes == 0 { "Sleep timer off".into() } else { format!("Sleep in {minutes} min") })).collect(),
            tooltip: Some("Sets the headphone's sleep timer. Selecting a duration restarts it.".into()), unknown_tip: None },
        MenuItem::Separator,
        MenuItem::Toggle { control: "idle".into(), tooltip: Some("Powers headphones off after 30 minutes with no audio input.".into()),
            unknown_tip: Some("The firmware did not report idle-off state. Refresh status retries the query.".into()) },
        MenuItem::Separator,
        refresh_action(),
        MenuItem::Separator,
        MenuItem::Action { label: "Power off headphones".into(), icon: "system-shutdown-symbolic".into(), command: Command::PowerOff,
            tooltip: Some("Stops audio and powers the headphones off. Use their power button to turn them on again.".into()) },
    ];
}

fn edifier_service(service: &str) -> Match {
    Match::Gatt {
        service: service.into(),
        notify: "48090001-1a48-11e9-ab14-d663bd873d93".into(),
        write: "48090002-1a48-11e9-ab14-d663bd873d93".into(),
    }
}
