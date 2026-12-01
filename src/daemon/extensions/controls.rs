use super::*;
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
pub(crate) struct Cache {
    values: BTreeMap<String, Value>,
    remembered: BTreeMap<String, i32>,
    queried: BTreeSet<u8>,
}

pub(crate) type Updates = Vec<(String, Option<Value>)>;

pub(crate) trait DeviceIo {
    // Cache values on receipt; return correlated fields so later notifications cannot confirm a write.
    async fn query(&self, command: u8) -> Result<Updates>;
    async fn write(&self, bytes: &[u8]) -> Result<()>;
    async fn send(&self, bytes: &[u8]) -> Result<()>;
    fn notification_based(&self) -> bool {
        false
    }
    async fn write_notified(
        &self,
        _bytes: &[u8],
        _keys: &[String],
        _timeout: Duration,
    ) -> Result<Updates> {
        Err("Device does not support notification confirmation".into())
    }
    fn expected_disconnect(&self) -> bool;
}

fn format_value(format: &Format, value: &Value) -> Option<String> {
    Some(match (format, value) {
        (Format::Signed, Value::Number(value)) => format!("{value:+}"),
        (Format::Fraction(max), Value::Number(value)) => format!("{value}/{max}"),
        (Format::Version, Value::Bytes(bytes)) => bytes
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join("."),
        (Format::Frequencies, Value::Numbers(values)) => format!(
            "{} Hz",
            values
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        (Format::Timer, Value::Number(0)) => "Off".into(),
        (Format::Timer, Value::Number(minutes)) => format!("{minutes} min"),
        (Format::Timer, Value::Active) => "On (duration not reported)".into(),
        _ => return None,
    })
}

struct Prepared {
    bytes: Vec<u8>,
    expected: Vec<(Expected, Value)>,
    settle: bool,
}

impl Session {
    pub fn copy_cache(&self, previous: &Self) {
        *self.cache.borrow_mut() = previous.cache.borrow().clone();
    }

    pub fn value(&self, key: &str) -> Option<Value> {
        self.cache.borrow().values.get(key).cloned()
    }

    pub fn number(&self, key: &str) -> Option<i32> {
        match self.value(key) {
            Some(Value::Number(value)) => Some(value),
            _ => None,
        }
    }

    pub fn boolean(&self, key: &str) -> Option<bool> {
        match self.value(key) {
            Some(Value::Bool(value)) => Some(value),
            _ => None,
        }
    }

    pub fn text(&self, key: &str) -> Option<String> {
        match self.value(key) {
            Some(Value::Text(value)) => Some(value),
            _ => None,
        }
    }

    pub fn update(&self, key: &str, value: Option<Value>) {
        let mut cache = self.cache.borrow_mut();
        if let Some(value) = value {
            if let Value::Number(number) = &value {
                if *number > 0 {
                    for control in &self.profile.controls {
                        if control.expected.key == key
                            && control.remember_nonzero.is_some()
                            && control.validate(&value).is_ok()
                        {
                            cache.remembered.insert(control.id.clone(), *number);
                        }
                    }
                }
            }
            cache.values.insert(key.into(), value);
        } else {
            cache.values.remove(key);
        }
    }

    pub fn retry_query(&self, command: u8) {
        self.cache.borrow_mut().queried.remove(&command);
    }

    pub fn notified(&self, command: u8) {
        for (notification, query) in &self.profile.invalidate_on {
            if *notification == command {
                self.retry_query(*query);
            }
        }
    }

    pub fn manual_refresh(&self) {
        for key in &self.profile.refresh_clear {
            self.update(key, None);
        }
        for command in &self.profile.refresh_retry {
            self.retry_query(*command);
        }
    }

    fn control(&self, id: &str) -> Result<&Control> {
        self.profile
            .controls
            .iter()
            .find(|control| control.id == id)
            .ok_or_else(|| "unsupported extension control".into())
    }

    // Public control IDs can differ from the normalized fields returned by a codec.
    fn control_value(&self, control: &Control) -> Option<Value> {
        self.value(&control.expected.key)
    }

    fn control_number(&self, control: &Control) -> Option<i32> {
        match self.control_value(control) {
            Some(Value::Number(value)) => Some(value),
            _ => None,
        }
    }

    fn control_bool(&self, control: &Control) -> Option<bool> {
        match self.control_value(control) {
            Some(Value::Bool(value)) => Some(value),
            _ => None,
        }
    }

    fn resolve(&self, source: &Source, requested: &Value) -> Value {
        match source {
            Source::Requested => requested.clone(),
            Source::Fixed(value) => value.clone(),
            Source::Cached { key, default } => self.value(key).unwrap_or_else(|| default.clone()),
        }
    }

    fn prepare_write(&self, control: &Control, requested: &Value) -> Result<Prepared> {
        control.validate(requested)?;
        if let Some(error) = &control.unavailable {
            if self.control_value(control).is_none() {
                return Err(error.clone().into());
            }
        }
        let write = control
            .writes
            .iter()
            .find(|write| write.when.as_ref().is_none_or(|value| value == requested))
            .ok_or("device setting has no write operation")?;
        let bytes = write
            .bytes
            .iter()
            .map(|byte| -> Result<u8> {
                match byte {
                    Byte::Literal(value) => Ok(*value),
                    Byte::Value { source, add } => {
                        let value = match self.resolve(source, requested) {
                            Value::Bool(value) => i32::from(value),
                            Value::Number(value) => value,
                            _ => return Err("packet parameter must be a number or boolean".into()),
                        };
                        Ok(value
                            .checked_add(*add)
                            .ok_or("packet parameter overflow")?
                            .try_into()?)
                    }
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let expected = std::iter::once(write.expected.as_ref().unwrap_or(&control.expected))
            .chain(&write.also)
            .map(|expected| (expected.clone(), self.resolve(&expected.source, requested)))
            .collect();
        let settle = control.readback.settle_when.iter().any(|expected| {
            self.value(&expected.key) != Some(self.resolve(&expected.source, requested))
        });
        Ok(Prepared {
            bytes,
            expected,
            settle,
        })
    }

    fn matches(expected: &Expected, value: &Value, actual: Option<&Value>) -> bool {
        match (actual, value) {
            (Some(Value::Number(actual)), Value::Number(target)) => {
                expected.min_actual.is_none_or(|min| *actual >= min)
                    && actual <= target
                    && i64::from(*target) - i64::from(*actual) <= i64::from(expected.early_by)
            }
            (Some(actual), target) => actual == target,
            _ => false,
        }
    }

    pub fn apply(&self, values: &Updates) {
        for (key, value) in values {
            self.update(key, value.clone());
        }
    }

    pub async fn queries(&self, io: &impl DeviceIo, queries: &[Query]) -> Result<()> {
        for query in queries {
            let needed = match &query.cache {
                QueryCache::Always => true,
                QueryCache::Missing(key) => self.value(key).is_none(),
                QueryCache::Once => !self.cache.borrow().queried.contains(&query.command),
            };
            if !needed {
                continue;
            }
            pause(query.delay_ms).await;
            match io.query(query.command).await {
                Ok(_) => {}
                Err(error)
                    if query.optional_timeout
                        && error.to_string() == self.profile.query_timeout => {}
                Err(error) => return Err(error),
            }
            self.cache.borrow_mut().queried.insert(query.command);
            pause(query.after_ms).await;
        }
        Ok(())
    }

    pub async fn set(&self, io: &impl DeviceIo, id: &str, value: &Value) -> Result<()> {
        let control = self.control(id)?;
        let prepared = self.prepare_write(control, value)?;
        let started = Instant::now();
        let mut response;
        if io.notification_based() {
            let keys = prepared
                .expected
                .iter()
                .map(|(e, _)| e.key.clone())
                .collect::<Vec<_>>();
            response = io
                .write_notified(
                    &prepared.bytes,
                    &keys,
                    Duration::from_millis(self.profile.query_timeout_ms),
                )
                .await?;
        } else {
            io.write(&prepared.bytes).await?;
            pause(control.readback.delay_ms).await;
            response = vec![];
            for attempt in 0..=control.readback.retries {
                response = io.query(control.getter).await?;
                if prepared.expected.iter().all(|(expected, value)| {
                    Self::matches(expected, value, response_value(&response, &expected.key))
                }) {
                    break;
                }
                if attempt < control.readback.retries {
                    pause(control.readback.retry_ms).await;
                }
            }
        }
        for (expected, value) in &prepared.expected {
            let actual = response_value(&response, &expected.key);
            if !Self::matches(expected, value, actual) {
                if actual == Some(&Value::Active) {
                    if let Some(error) = &expected.unknown_error {
                        return Err(error.clone().into());
                    }
                }
                return Err(control.failure.clone().into());
            }
        }
        if prepared.settle && control.readback.settle_ms != 0 {
            if let Some(left) =
                Duration::from_millis(control.readback.settle_ms).checked_sub(started.elapsed())
            {
                glib::timeout_future(left).await;
            }
        }
        Ok(())
    }

    pub async fn power_off(&self, io: &impl DeviceIo) -> Result<()> {
        let operation = self
            .profile
            .power_off
            .as_ref()
            .ok_or("device cannot be powered off")?;
        let result = io.send(&operation.bytes).await;
        if result.is_err() {
            if !io.expected_disconnect() {
                pause(operation.disconnect_grace_ms).await;
            }
            if io.expected_disconnect() {
                return Ok(());
            }
        }
        result
    }

    pub fn status(&self) -> Option<String> {
        let parts: Vec<_> = self
            .profile
            .status
            .iter()
            .filter_map(|item| match item {
                StatusItem::Choice(key) => {
                    let control = self.control(key).ok()?;
                    let value = self.control_number(control)?;
                    match &control.kind {
                        Kind::Choice(options) => Some(
                            options
                                .iter()
                                .find(|(option, _)| *option == value)
                                .map(|(_, name)| name.clone())
                                .unwrap_or_else(|| "Unknown".into()),
                        ),
                        _ => None,
                    }
                }
                StatusItem::Enabled { key, label } => {
                    (self.boolean(key) == Some(true)).then(|| label.clone())
                }
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    pub fn rows(&self, device: &str, busy: bool) -> Vec<Row> {
        let mut rows = vec![];
        for item in &self.profile.menu {
            match item {
                MenuItem::Separator => rows.push(Row::separator(0)),
                MenuItem::Choices {
                    control,
                    options,
                    tooltip,
                    unknown_tip,
                } => {
                    let Ok(spec) = self.control(control) else {
                        continue;
                    };
                    let current = self.control_value(spec);
                    for (value, label) in options {
                        let mut row =
                            self.control_row(device, spec, label, Value::Number(*value), busy);
                        row.toggle_type = Some("radio");
                        row.toggle_state = current
                            .as_ref()
                            .map(|current| current == &Value::Number(*value));
                        row.tooltip = tooltip.clone();
                        if let Some((option, key, tip)) = unknown_tip {
                            if option == value && self.value(key).is_none() {
                                row.tooltip = Some(tip.clone());
                            }
                        }
                        rows.push(row);
                    }
                }
                MenuItem::Toggle {
                    control,
                    tooltip,
                    unknown_tip,
                } => {
                    let Ok(spec) = self.control(control) else {
                        continue;
                    };
                    let current = self.control_bool(spec);
                    let mut row = self.control_row(
                        device,
                        spec,
                        &spec.label,
                        Value::Bool(!current.unwrap_or(false)),
                        busy,
                    );
                    row.toggle_type = Some("checkmark");
                    row.toggle_state = current;
                    row.sensitive &= current.is_some();
                    row.tooltip = if current.is_none() {
                        unknown_tip.clone().or_else(|| tooltip.clone())
                    } else {
                        tooltip.clone()
                    };
                    rows.push(row);
                }
                MenuItem::Stepper {
                    control,
                    format,
                    unknown,
                    decrease,
                    increase,
                    tooltip,
                } => {
                    let Ok(spec) = self.control(control) else {
                        continue;
                    };
                    let current = self.control_number(spec);
                    let label = self
                        .control_value(spec)
                        .and_then(|value| format_value(format, &value))
                        .unwrap_or_else(|| unknown.clone());
                    rows.push(info_row(
                        &format!("{}: {label}", spec.label),
                        &spec.icon,
                        None,
                    ));
                    for (label, step) in [(decrease, -1), (increase, 1)] {
                        let target = current.unwrap_or(0).saturating_add(step);
                        let mut row =
                            self.control_row(device, spec, label, Value::Number(target), busy);
                        row.sensitive &=
                            current.is_some() && spec.validate(&Value::Number(target)).is_ok();
                        row.tooltip = tooltip.clone();
                        rows.push(row);
                    }
                }
                MenuItem::Mute {
                    control,
                    label,
                    icon,
                    muted_tip,
                    unmuted_tip,
                } => {
                    let Ok(spec) = self.control(control) else {
                        continue;
                    };
                    let current = self.control_number(spec);
                    let restore = self
                        .cache
                        .borrow()
                        .remembered
                        .get(control)
                        .copied()
                        .or(spec.remember_nonzero)
                        .unwrap_or(1);
                    let mut row = self.control_row(
                        device,
                        spec,
                        label,
                        Value::Number(if current == Some(0) { restore } else { 0 }),
                        busy,
                    );
                    row.icon = icon.clone();
                    row.toggle_type = Some("checkmark");
                    row.toggle_state = current.map(|value| value == 0);
                    row.tooltip = Some(if current == Some(0) {
                        muted_tip.replace("{restore}", &restore.to_string())
                    } else {
                        unmuted_tip.clone()
                    });
                    rows.push(row);
                }
                MenuItem::Info {
                    key,
                    label,
                    format,
                    unknown,
                    optional,
                    icon,
                    tooltip,
                } => {
                    let value = self.value(key);
                    if *optional && value.is_none() {
                        continue;
                    }
                    let text = value
                        .and_then(|value| format_value(format, &value))
                        .unwrap_or_else(|| unknown.clone());
                    rows.push(info_row(&format!("{label}: {text}"), icon, tooltip.clone()));
                }
                MenuItem::Action {
                    label,
                    icon,
                    command,
                    tooltip,
                } => {
                    let mut row = Row::new(
                        0,
                        label,
                        icon,
                        Action::Extension(device.into(), command.clone()),
                    );
                    row.sensitive = !busy;
                    row.tooltip = tooltip.clone();
                    rows.push(row);
                }
                MenuItem::Details {
                    key,
                    loading,
                    unavailable,
                } => {
                    if let Some(Value::Rows(details)) = self.value(key) {
                        rows.extend(details.iter().map(|(label, tip)| {
                            info_row(
                                label,
                                "dialog-information-symbolic",
                                (!tip.is_empty()).then(|| tip.clone()),
                            )
                        }));
                    } else {
                        rows.push(info_row(
                            if busy { loading } else { unavailable },
                            "dialog-information-symbolic",
                            self.error
                                .borrow()
                                .clone()
                                .filter(|error| !error.is_empty()),
                        ));
                    }
                }
            }
        }
        rows
    }

    fn control_row(
        &self,
        device: &str,
        control: &Control,
        label: &str,
        target: Value,
        busy: bool,
    ) -> Row {
        let valid = control.validate(&target).is_ok();
        let mut row = Row::new(
            0,
            label,
            &control.icon,
            Action::Extension(device.into(), Command::Set(control.id.clone(), target)),
        );
        row.sensitive = !busy && self.control_value(control).is_some() && valid;
        row
    }
}

fn response_value<'a>(values: &'a Updates, key: &str) -> Option<&'a Value> {
    values
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| value.as_ref())
}

fn info_row(label: &str, icon: &str, tooltip: Option<String>) -> Row {
    let mut row = Row::new(0, label, icon, Action::None);
    row.sensitive = false;
    row.tooltip = tooltip;
    row
}

async fn pause(ms: u64) {
    if ms != 0 {
        glib::timeout_future(Duration::from_millis(ms)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::block_on;
    use std::collections::VecDeque;

    type Answer = (u8, Vec<(&'static str, Value)>);

    struct Io<'a> {
        state: &'a Session,
        answers: RefCell<VecDeque<Answer>>,
        errors: RefCell<BTreeMap<u8, String>>,
        writes: RefCell<Vec<Vec<u8>>>,
        queries: RefCell<Vec<u8>>,
        disconnected: Cell<bool>,
        send_error: Cell<bool>,
        unsolicited: RefCell<Vec<(&'static str, Value)>>,
    }

    impl<'a> Io<'a> {
        fn new(state: &'a Session, answers: Vec<Answer>) -> Self {
            Self {
                state,
                answers: RefCell::new(answers.into()),
                errors: RefCell::new(BTreeMap::new()),
                writes: RefCell::new(vec![]),
                queries: RefCell::new(vec![]),
                disconnected: Cell::new(false),
                send_error: Cell::new(false),
                unsolicited: RefCell::new(vec![]),
            }
        }
    }

    impl DeviceIo for Io<'_> {
        async fn query(&self, command: u8) -> Result<Updates> {
            self.queries.borrow_mut().push(command);
            if let Some(error) = self.errors.borrow().get(&command) {
                return Err(error.clone().into());
            }
            let (expected, values) = self
                .answers
                .borrow_mut()
                .pop_front()
                .ok_or("unexpected query")?;
            assert_eq!(command, expected);
            for (key, value) in self.unsolicited.borrow_mut().drain(..) {
                self.state.update(key, Some(value));
            }
            for (key, value) in &values {
                self.state.update(key, Some(value.clone()));
            }
            Ok(values
                .into_iter()
                .map(|(key, value)| (key.into(), Some(value)))
                .collect())
        }
        async fn write(&self, bytes: &[u8]) -> Result<()> {
            self.writes.borrow_mut().push(bytes.to_vec());
            Ok(())
        }
        async fn send(&self, bytes: &[u8]) -> Result<()> {
            self.writes.borrow_mut().push(bytes.to_vec());
            if self.send_error.get() {
                Err("ATT error".into())
            } else {
                Ok(())
            }
        }
        fn expected_disconnect(&self) -> bool {
            self.disconnected.get()
        }
    }

    fn state(model: EdifierCodec) -> Session {
        let mut profile = super::super::profiles::builtin_profiles()
            .into_iter()
            .find(|profile| profile.backend == Backend::Edifier(model))
            .unwrap();
        let data = Rc::get_mut(&mut profile).unwrap();
        for control in &mut data.controls {
            control.readback.delay_ms = 0;
            control.readback.retry_ms = 0;
            control.readback.settle_ms = 0;
        }
        for query in data.prepare.iter_mut().chain(&mut data.refresh) {
            query.delay_ms = 0;
            query.after_ms = 0;
        }
        data.power_off.as_mut().unwrap().disconnect_grace_ms = 0;
        Session::new(profile)
    }

    fn packet(state: &Session, id: &str, value: Value) -> Result<Vec<u8>> {
        state
            .prepare_write(state.control(id)?, &value)
            .map(|prepared| prepared.bytes)
    }

    #[test]
    fn hardcoded_operations_keep_captured_payloads_and_bounds() {
        let first = state(EdifierCodec::V1);
        first.update("idle", Some(Value::Bool(false)));
        for (key, value, bytes) in [
            ("noise", Value::Number(1), vec![0xC1, 1]),
            ("ambient", Value::Number(-3), vec![0xC1, 3, 3]),
            ("ambient", Value::Number(3), vec![0xC1, 3, 9]),
            ("game", Value::Bool(true), vec![9, 1]),
            ("prompt", Value::Number(0), vec![6, 0]),
            ("sleep", Value::Number(30), vec![0xD1, 0, 30]),
            ("sleep", Value::Number(0), vec![0xD2]),
            ("idle", Value::Bool(true), vec![0xD6, 1]),
        ] {
            assert_eq!(packet(&first, key, value).unwrap(), bytes);
        }
        for (key, value) in [
            ("ambient", Value::Number(-4)),
            ("ambient", Value::Number(4)),
            ("prompt", Value::Number(16)),
            ("prompt", Value::Number(-1)),
            ("sleep", Value::Number(181)),
            ("game", Value::Number(1)),
            ("missing", Value::Bool(false)),
        ] {
            assert!(packet(&first, key, value).is_err());
        }
        let second = state(EdifierCodec::V2);
        assert_eq!(
            packet(&second, "noise", Value::Number(5)).unwrap(),
            [0xC1, 16, 5]
        );
        assert_eq!(
            packet(&second, "noise", Value::Number(4)).unwrap(),
            [0xC1, 16, 4, 6]
        );
        second.update("ambient", Some(Value::Number(1)));
        assert_eq!(
            packet(&second, "noise", Value::Number(4)).unwrap(),
            [0xC1, 16, 4, 7]
        );
        assert_eq!(
            packet(&second, "ambient", Value::Number(1)).unwrap(),
            [0xC1, 16, 4, 7]
        );
        assert_eq!(
            packet(&second, "game", Value::Bool(true)).unwrap(),
            [9, 1, 6]
        );
        assert_eq!(packet(&second, "game", Value::Bool(false)).unwrap(), [9, 0]);
        assert!(packet(&second, "idle", Value::Bool(true)).is_err());
    }

    #[test]
    fn readback_retries_and_requires_fresh_values_for_every_effect() {
        let state = state(EdifierCodec::V2);
        let io = Io::new(
            &state,
            vec![
                (8, vec![("game", Value::Bool(false))]),
                (8, vec![("game", Value::Bool(false))]),
                (8, vec![("game", Value::Bool(true))]),
            ],
        );
        block_on(state.set(&io, "game", &Value::Bool(true))).unwrap();
        assert_eq!(*io.queries.borrow(), [8, 8, 8]);
        assert_eq!(*io.writes.borrow(), [vec![9, 1, 6]]);
        state.update("ambient", Some(Value::Number(1)));
        let io = Io::new(&state, vec![(0xCC, vec![("noise", Value::Number(4))])]);
        io.unsolicited
            .borrow_mut()
            .push(("ambient", Value::Number(1)));
        assert!(
            block_on(state.set(&io, "ambient", &Value::Number(1))).is_err(),
            "cached strength cannot confirm a write"
        );
        let io = Io::new(
            &state,
            vec![(
                0xCC,
                vec![("noise", Value::Number(1)), ("ambient", Value::Number(1))],
            )],
        );
        assert!(
            block_on(state.set(&io, "ambient", &Value::Number(1))).is_err(),
            "strength write must also select ambient mode"
        );
    }

    #[test]
    fn timer_verification_distinguishes_off_minutes_and_unknown_duration() {
        let state = state(EdifierCodec::V1);
        let io = Io::new(&state, vec![(0xD3, vec![("sleep", Value::Number(29))])]);
        block_on(state.set(&io, "sleep", &Value::Number(30))).unwrap();
        let io = Io::new(&state, vec![(0xD3, vec![("sleep", Value::Number(0))])]);
        assert!(block_on(state.set(&io, "sleep", &Value::Number(1))).is_err());
        let io = Io::new(&state, vec![(0xD3, vec![("sleep", Value::Active)])]);
        assert!(block_on(state.set(&io, "sleep", &Value::Number(30)))
            .unwrap_err()
            .to_string()
            .contains("did not report the sleep duration"));
        let io = Io::new(&state, vec![(0xD3, vec![("sleep", Value::Number(0))])]);
        block_on(state.set(&io, "sleep", &Value::Number(0))).unwrap();
    }

    #[test]
    fn query_cache_and_optional_timeout_policy_survive_reconnections() {
        let state = state(EdifierCodec::V1);
        let io = Io::new(
            &state,
            vec![
                (0xCC, vec![]),
                (8, vec![]),
                (5, vec![]),
                (0xC6, vec![("firmware", Value::Bytes(vec![1, 0, 1]))]),
                (0xD0, vec![]),
                (0xD3, vec![]),
            ],
        );
        io.errors
            .borrow_mut()
            .insert(0xD7, state.profile.query_timeout.clone());
        block_on(state.queries(&io, &state.profile.refresh)).unwrap();
        let next = Session::new(state.profile.clone());
        next.copy_cache(&state);
        let io = Io::new(
            &next,
            vec![
                (0xCC, vec![]),
                (8, vec![]),
                (5, vec![]),
                (0xD0, vec![]),
                (0xD3, vec![]),
            ],
        );
        block_on(next.queries(&io, &next.profile.refresh)).unwrap();
        assert_eq!(*io.queries.borrow(), [0xCC, 8, 5, 0xD0, 0xD3]);
        next.notified(0xD6);
        assert!(!next.cache.borrow().queried.contains(&0xD7));
        next.manual_refresh();
        let io = Io::new(
            &next,
            vec![
                (0xCC, vec![]),
                (8, vec![]),
                (5, vec![]),
                (0xD0, vec![]),
                (0xD3, vec![]),
            ],
        );
        io.errors
            .borrow_mut()
            .insert(0xD7, "permission denied".into());
        assert_eq!(
            block_on(next.queries(&io, &next.profile.refresh))
                .unwrap_err()
                .to_string(),
            "permission denied"
        );
        assert!(!next.cache.borrow().queried.contains(&0xD7));
    }

    #[test]
    fn menus_keep_unknown_states_bounds_mute_restore_and_timer_labels() {
        let state = state(EdifierCodec::V1);
        state.update("prompt", Some(Value::Number(10)));
        state.update("prompt", Some(Value::Number(0)));
        state.update("sleep", Some(Value::Active));
        let rows = state.rows("/device", false);
        let mute = rows
            .iter()
            .find(|row| row.text.as_deref() == Some("Mute prompts"))
            .unwrap();
        assert_eq!(
            mute.action,
            Action::Extension(
                "/device".into(),
                Command::Set("prompt".into(), Value::Number(10))
            )
        );
        assert_eq!(mute.toggle_state, Some(true));
        assert!(rows
            .iter()
            .any(|row| row.text.as_deref() == Some("Sleep timer: On (duration not reported)")));
        let idle = rows
            .iter()
            .find(|row| row.text.as_deref() == Some("Idle power-off after 30 min"))
            .unwrap();
        assert!(!idle.sensitive);
        assert_eq!(idle.toggle_state, None);
        state.update("prompt", Some(Value::Number(15)));
        let rows = state.rows("/device", false);
        assert!(
            !rows
                .iter()
                .find(|row| row.text.as_deref() == Some("Prompts louder"))
                .unwrap()
                .sensitive
        );
        assert!(state
            .rows("/device", true)
            .iter()
            .all(|row| !row.sensitive || row.text.is_none()));
    }

    #[test]
    fn power_off_accepts_only_the_expected_disconnect_error() {
        let state = state(EdifierCodec::V1);
        let io = Io::new(&state, vec![]);
        io.send_error.set(true);
        assert!(block_on(state.power_off(&io)).is_err());
        io.disconnected.set(true);
        block_on(state.power_off(&io)).unwrap();
        assert_eq!(*io.writes.borrow(), [vec![0xCE], vec![0xCE]]);
    }
}
