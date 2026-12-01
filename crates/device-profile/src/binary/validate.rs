use super::Error;
use crate::*;
use std::collections::HashSet;

fn require(valid: bool, reason: &'static str) -> Result<(), Error> {
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid(reason))
    }
}

fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && value.as_bytes()[0].is_ascii_alphanumeric()
}

fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn selector(key: &MatchKey) -> Result<String, Error> {
    match key {
        MatchKey::Service(service) => {
            require(uuid(service), "invalid service UUID")?;
            Ok(format!("service:{}", service.to_ascii_lowercase()))
        }
        MatchKey::Sdp { service, models } => {
            require(uuid(service), "invalid SDP service UUID")?;
            let mut unique = std::collections::BTreeSet::new();
            require(
                models.iter().all(|m| id(m) && unique.insert(m)),
                "invalid or duplicate SDP model",
            )?;
            Ok(format!("sdp:{}:{unique:?}", service.to_ascii_lowercase()))
        }
        MatchKey::Modalias(prefix) => {
            require(
                !prefix.is_empty()
                    && prefix.len() <= 128
                    && prefix
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b':'),
                "invalid modalias prefix",
            )?;
            Ok(format!("modalias:{prefix}"))
        }
    }
}

pub(super) fn index(index: &DeviceIndex) -> Result<(), Error> {
    let mut ids = HashSet::new();
    let mut keys = HashSet::new();
    let mut sdp_models = HashSet::new();
    require(
        index.entries.len() <= super::MAX_DEVICES,
        "too many devices",
    )?;
    for entry in &index.entries {
        require(
            id(&entry.id) && id(&entry.plugin),
            "invalid profile or plugin ID",
        )?;
        require(ids.insert(&entry.id), "duplicate profile ID")?;
        if let MatchKey::Sdp { service, models } = &entry.matching {
            let models = if models.is_empty() {
                vec![String::new()]
            } else {
                models.clone()
            };
            for model in models {
                require(
                    sdp_models.insert((service.to_ascii_lowercase(), model)),
                    "overlapping SDP model selectors",
                )?;
            }
        }
        require(
            keys.insert(selector(&entry.matching)?),
            "duplicate device selector",
        )?;
    }
    Ok(())
}

fn delay(ms: u64) -> Result<(), Error> {
    require(ms <= 30_000, "delay exceeds 30 seconds")
}

fn expected(check: &Expected) -> Result<(), Error> {
    require(id(&check.key), "invalid expected value key")?;
    require(check.early_by >= 0, "negative readback tolerance")?;
    if let Source::Cached { key, .. } = &check.source {
        require(id(key), "invalid cached value key")?;
    }
    Ok(())
}

fn scalar(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(value) => Some(i64::from(*value)),
        Value::Number(value) => Some(i64::from(*value)),
        _ => None,
    }
}

fn parameter(
    source: &Source,
    add: i32,
    control: &Control,
    when: Option<&Value>,
) -> Result<(), Error> {
    let bounds = match source {
        Source::Requested => match when {
            Some(value) => scalar(value).map(|v| (v, v)),
            None => match &control.kind {
                Kind::Bool => Some((0, 1)),
                Kind::Number { min, max } => Some((i64::from(*min), i64::from(*max))),
                Kind::Choice(options) => options
                    .iter()
                    .map(|(v, _)| i64::from(*v))
                    .min()
                    .zip(options.iter().map(|(v, _)| i64::from(*v)).max()),
            },
        },
        Source::Fixed(value) => scalar(value).map(|v| (v, v)),
        Source::Cached { key, default } => {
            require(id(key), "invalid cached value key")?;
            scalar(default).map(|v| (v, v))
        }
    };
    require(
        bounds.is_some_and(|(min, max)| min + i64::from(add) >= 0 && max + i64::from(add) <= 255),
        "packet parameter does not fit a byte",
    )
}

pub(super) fn profile(profile: &Profile) -> Result<(), Error> {
    index(&DeviceIndex {
        entries: vec![IndexEntry::from_profile(profile)],
    })?;
    require(!profile.name.is_empty(), "empty device name")?;
    match (&profile.backend, &profile.matching) {
        (Backend::Edifier(_), Match::Gatt { notify, write, .. }) => {
            require(uuid(notify) && uuid(write), "invalid characteristic UUID")?;
        }
        (Backend::Aap, Match::Sdp { .. }) => {
            require(
                profile.prepare.is_empty()
                    && profile.refresh.is_empty()
                    && profile.power_off.is_none()
                    && profile.hid_features.is_empty(),
                "AAP uses pushed state, not queries",
            )?;
        }
        (Backend::Hidpp(_), Match::Modalias(_)) => {
            require(
                profile.controls.is_empty()
                    && profile.prepare.is_empty()
                    && profile.refresh.is_empty()
                    && profile.power_off.is_none(),
                "HID++ backend is read-only",
            )?;
        }
        _ => return Err(Error::Invalid("backend and transport disagree")),
    }
    require(profile.query_timeout_ms > 0, "zero query timeout")?;
    delay(profile.query_timeout_ms)?;
    let mut ids = HashSet::new();
    require(profile.controls.len() <= 64, "too many controls")?;
    for control in &profile.controls {
        require(
            id(&control.id) && ids.insert(&control.id),
            "invalid or duplicate control ID",
        )?;
        match &control.kind {
            Kind::Number { min, max } => require(min <= max, "inverted control bounds")?,
            Kind::Choice(options) => {
                let mut values = HashSet::new();
                require(
                    !options.is_empty() && options.iter().all(|(v, _)| values.insert(v)),
                    "empty or duplicate choices",
                )?;
            }
            Kind::Bool => {}
        }
        if let Some(value) = control.remember_nonzero {
            require(
                value > 0 && control.validate(&Value::Number(value)).is_ok(),
                "invalid remembered value",
            )?;
        }
        require(
            !control.writes.is_empty() && control.writes.len() <= 16,
            "invalid write count",
        )?;
        for (i, write) in control.writes.iter().enumerate() {
            require(
                write
                    .when
                    .as_ref()
                    .is_none_or(|value| control.validate(value).is_ok()),
                "invalid write condition",
            )?;
            require(
                write.when.is_some() || i + 1 == control.writes.len(),
                "unreachable write branch",
            )?;
            require(
                !write.bytes.is_empty() && write.bytes.len() <= 255,
                "invalid packet length",
            )?;
            for byte in &write.bytes {
                if let Byte::Value { source, add } = byte {
                    parameter(source, *add, control, write.when.as_ref())?;
                }
            }
            require(write.also.len() <= 16, "too many side effects")?;
            for check in write.also.iter().chain(write.expected.iter()) {
                expected(check)?;
            }
        }
        expected(&control.expected)?;
        let readback = &control.readback;
        require(
            readback.retries <= 16 && readback.settle_when.len() <= 16,
            "excessive readback policy",
        )?;
        for ms in [readback.delay_ms, readback.retry_ms, readback.settle_ms] {
            delay(ms)?;
        }
        for check in &readback.settle_when {
            expected(check)?;
        }
    }
    for query in profile.prepare.iter().chain(&profile.refresh) {
        delay(query.delay_ms)?;
        delay(query.after_ms)?;
        if let QueryCache::Missing(key) = &query.cache {
            require(id(key), "invalid query cache key")?;
        }
    }
    for key in &profile.refresh_clear {
        require(id(key), "invalid refresh cache key")?;
    }
    if let Some(power) = &profile.power_off {
        require(
            !power.bytes.is_empty() && power.bytes.len() <= 255,
            "invalid power-off packet",
        )?;
        delay(power.disconnect_grace_ms)?;
    }
    let find = |id: &str| {
        profile
            .controls
            .iter()
            .find(|c| c.id == id)
            .ok_or(Error::Invalid("unknown control reference"))
    };
    for item in &profile.menu {
        match item {
            MenuItem::Choices {
                control, options, ..
            } => {
                let spec = find(control)?;
                require(
                    !options.is_empty()
                        && options
                            .iter()
                            .all(|(v, _)| spec.validate(&Value::Number(*v)).is_ok()),
                    "invalid menu choices",
                )?;
            }
            MenuItem::Toggle { control, .. } => require(
                matches!(find(control)?.kind, Kind::Bool),
                "toggle needs boolean control",
            )?,
            MenuItem::Stepper { control, .. } => require(
                matches!(find(control)?.kind, Kind::Number { .. }),
                "stepper needs numeric control",
            )?,
            MenuItem::Mute { control, .. } => {
                let spec = find(control)?;
                require(
                    matches!(spec.kind, Kind::Number { .. })
                        && spec.validate(&Value::Number(0)).is_ok(),
                    "mute needs numeric control including zero",
                )?;
            }
            MenuItem::Action {
                command: Command::Set(control, value),
                ..
            } => {
                require(
                    find(control)?.validate(value).is_ok(),
                    "invalid action value",
                )?;
            }
            MenuItem::Action {
                command: Command::PowerOff,
                ..
            } => require(
                profile.power_off.is_some(),
                "power-off action without packet",
            )?,
            MenuItem::Info { key, .. } | MenuItem::Details { key, .. } => {
                require(id(key), "invalid menu cache key")?
            }
            _ => {}
        }
    }
    for status in &profile.status {
        match status {
            StatusItem::Choice(control) => require(
                matches!(find(control)?.kind, Kind::Choice(_)),
                "choice status needs choice control",
            )?,
            StatusItem::Enabled { key, .. } => require(id(key), "invalid status cache key")?,
        }
    }
    Ok(())
}
