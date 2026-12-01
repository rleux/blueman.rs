//! Owned device descriptions shared by the applet and the profile compiler.
//! Runtime sessions, transports and rendering stay in the daemon.

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EdifierCodec {
    #[default]
    V1,
    V2,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Number(i32),
    Text(String),
    Bytes(#[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))] Vec<u8>),
    Numbers(#[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))] Vec<i32>),
    Rows(
        #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))] Vec<(String, String)>,
    ),
    Active,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Refresh,
    Set(String, Value),
    PowerOff,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Backend {
    Edifier(EdifierCodec),
    Hidpp(u16),
    Aap,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Match {
    Gatt {
        service: String,
        notify: String,
        write: String,
    },
    Modalias(String),
    Sdp {
        service: String,
        #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
        models: Vec<String>,
    },
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub plugin: String,
    pub icon: String,
    pub backend: Backend,
    pub matching: Match,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub controls: Vec<Control>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub menu: Vec<MenuItem>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub prepare: Vec<Query>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub refresh: Vec<Query>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub refresh_clear: Vec<String>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub refresh_retry: Vec<u8>,
    pub query_timeout: String,
    pub query_timeout_ms: u64,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub invalidate_on: Vec<(u8, u8)>,
    pub power_off: Option<PowerOff>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub hid_features: Vec<u16>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub status: Vec<StatusItem>,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Number {
        min: i32,
        max: i32,
    },
    Choice(
        #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))] Vec<(i32, String)>,
    ),
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Requested,
    Fixed(Value),
    Cached { key: String, default: Value },
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Byte {
    Literal(u8),
    Value { source: Source, add: i32 },
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct Expected {
    pub key: String,
    pub source: Source,
    pub early_by: i32,
    pub min_actual: Option<i32>,
    pub unknown_error: Option<String>,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct Write {
    pub when: Option<Value>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub bytes: Vec<Byte>,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub also: Vec<Expected>,
    pub expected: Option<Expected>,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct Readback {
    pub delay_ms: u64,
    pub retries: u32,
    pub retry_ms: u64,
    pub settle_ms: u64,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub settle_when: Vec<Expected>,
}

impl Default for Readback {
    fn default() -> Self {
        Self {
            delay_ms: 150,
            retries: 0,
            retry_ms: 500,
            settle_ms: 0,
            settle_when: vec![],
        }
    }
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub kind: Kind,
    pub getter: u8,
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub writes: Vec<Write>,
    pub expected: Expected,
    pub readback: Readback,
    pub unavailable: Option<String>,
    pub remember_nonzero: Option<i32>,
    pub failure: String,
}

impl Control {
    pub fn validate(&self, value: &Value) -> Result<(), InvalidValue> {
        let valid = match (&self.kind, value) {
            (Kind::Bool, Value::Bool(_)) => true,
            (Kind::Number { min, max }, Value::Number(value)) => (*min..=*max).contains(value),
            (Kind::Choice(options), Value::Number(value)) => {
                options.iter().any(|(option, _)| option == value)
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(InvalidValue)
        }
    }
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum QueryCache {
    Always,
    Missing(String),
    Once,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub command: u8,
    pub cache: QueryCache,
    pub delay_ms: u64,
    pub after_ms: u64,
    pub optional_timeout: bool,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct PowerOff {
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
    pub bytes: Vec<u8>,
    pub disconnect_grace_ms: u64,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Format {
    Signed,
    Fraction(i32),
    Version,
    Frequencies,
    Timer,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum MenuItem {
    Separator,
    Choices {
        control: String,
        #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
        options: Vec<(i32, String)>,
        tooltip: Option<String>,
        unknown_tip: Option<(i32, String, String)>,
    },
    Toggle {
        control: String,
        tooltip: Option<String>,
        unknown_tip: Option<String>,
    },
    Stepper {
        control: String,
        format: Format,
        unknown: String,
        decrease: String,
        increase: String,
        tooltip: Option<String>,
    },
    Mute {
        control: String,
        label: String,
        icon: String,
        muted_tip: String,
        unmuted_tip: String,
    },
    Info {
        key: String,
        label: String,
        format: Format,
        unknown: String,
        optional: bool,
        icon: String,
        tooltip: Option<String>,
    },
    Action {
        label: String,
        icon: String,
        command: Command,
        tooltip: Option<String>,
    },
    Details {
        key: String,
        loading: String,
        unavailable: String,
    },
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum StatusItem {
    Choice(String),
    Enabled { key: String, label: String },
}

impl Profile {
    pub fn service(&self, uuid: &str) -> bool {
        matches!(&self.matching, Match::Gatt { service, .. } if service.eq_ignore_ascii_case(uuid))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidValue;

impl std::fmt::Display for InvalidValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Invalid device setting value")
    }
}

impl std::error::Error for InvalidValue {}

/// The daemon keeps only these selectors resident, loading full profiles on demand.
#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceIndex {
    #[cfg_attr(feature = "binary", serde(with = "crate::binary::entries"))]
    pub entries: Vec<IndexEntry>,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub struct IndexEntry {
    pub id: String,
    pub plugin: String,
    pub matching: MatchKey,
}

#[cfg_attr(feature = "binary", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum MatchKey {
    Service(String),
    Modalias(String),
    Sdp {
        service: String,
        #[cfg_attr(feature = "binary", serde(with = "crate::binary::items"))]
        models: Vec<String>,
    },
}

impl IndexEntry {
    pub fn from_profile(profile: &Profile) -> Self {
        Self {
            id: profile.id.clone(),
            plugin: profile.plugin.clone(),
            matching: match &profile.matching {
                Match::Gatt { service, .. } => MatchKey::Service(service.clone()),
                Match::Modalias(prefix) => MatchKey::Modalias(prefix.clone()),
                Match::Sdp { service, models } => MatchKey::Sdp {
                    service: service.clone(),
                    models: models.clone(),
                },
            },
        }
    }
}

#[cfg(feature = "binary")]
pub mod binary;

#[cfg(feature = "database")]
pub mod database;
