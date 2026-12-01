use blueman_rs_profile::*;
use kdl::{KdlDocument, KdlNode, KdlValue};
use std::collections::{BTreeMap, VecDeque};

type Result<T> = std::result::Result<T, String>;

trait Atom: Sized {
    fn atom(value: &KdlValue) -> Option<Self>;
}
impl Atom for String {
    fn atom(value: &KdlValue) -> Option<Self> {
        value.as_string().map(str::to_owned)
    }
}
impl Atom for bool {
    fn atom(value: &KdlValue) -> Option<Self> {
        value.as_bool()
    }
}
macro_rules! integer {
    ($($ty:ty),*) => { $(impl Atom for $ty {
        fn atom(value: &KdlValue) -> Option<Self> { value.as_integer()?.try_into().ok() }
    })* };
}
integer!(u8, u16, u32, u64, i32);
impl Atom for Value {
    fn atom(value: &KdlValue) -> Option<Self> {
        match value {
            KdlValue::Bool(v) => Some(Value::Bool(*v)),
            KdlValue::Integer(v) => i32::try_from(*v).ok().map(Value::Number),
            KdlValue::String(v) => Some(Value::Text(v.clone())),
            _ => None,
        }
    }
}

struct Node<'a> {
    raw: &'a KdlNode,
    args: VecDeque<&'a KdlValue>,
    props: BTreeMap<&'a str, &'a KdlValue>,
    children: Vec<&'a KdlNode>,
}
impl<'a> Node<'a> {
    fn new(raw: &'a KdlNode) -> Result<Self> {
        let mut node = Self {
            raw,
            args: VecDeque::new(),
            props: BTreeMap::new(),
            children: raw
                .children()
                .map(|d| d.nodes().iter().collect())
                .unwrap_or_default(),
        };
        if raw.ty().is_some() {
            return Err(node.error("type annotations are not supported"));
        }
        for entry in raw.entries() {
            if entry.ty().is_some() {
                return Err(node.error("type annotations are not supported"));
            }
            if let Some(name) = entry.name() {
                if node.props.insert(name.value(), entry.value()).is_some() {
                    return Err(node.error(&format!("duplicate property {}", name.value())));
                }
            } else {
                node.args.push_back(entry.value());
            }
        }
        Ok(node)
    }
    fn error(&self, message: &str) -> String {
        format!(
            "{} at byte {}: {message}",
            self.raw.name().value(),
            self.raw.span().offset()
        )
    }
    fn arg<T: Atom>(&mut self) -> Result<T> {
        self.args
            .pop_front()
            .and_then(T::atom)
            .ok_or_else(|| self.error("missing or invalid argument"))
    }
    fn args<T: Atom>(&mut self) -> Result<Vec<T>> {
        let mut values = Vec::new();
        while !self.args.is_empty() {
            values.push(self.arg()?);
        }
        Ok(values)
    }
    fn optional<T: Atom>(&mut self, key: &str) -> Result<Option<T>> {
        self.props
            .remove(key)
            .map(|v| T::atom(v).ok_or_else(|| self.error(&format!("invalid {key}"))))
            .transpose()
    }
    fn required<T: Atom>(&mut self, key: &str) -> Result<T> {
        self.optional(key)?
            .ok_or_else(|| self.error(&format!("missing {key}")))
    }
    fn default<T: Atom>(&mut self, key: &str, default: T) -> Result<T> {
        Ok(self.optional(key)?.unwrap_or(default))
    }
    fn many(&mut self, name: &str) -> Result<Vec<Node<'a>>> {
        let mut found = Vec::new();
        let mut remaining = Vec::new();
        for child in self.children.drain(..) {
            if child.name().value() == name {
                found.push(Node::new(child)?);
            } else {
                remaining.push(child);
            }
        }
        self.children = remaining;
        Ok(found)
    }
    fn one(&mut self, name: &str) -> Result<Option<Node<'a>>> {
        let mut nodes = self.many(name)?;
        if nodes.len() > 1 {
            return Err(self.error(&format!("duplicate {name} node")));
        }
        Ok(nodes.pop())
    }
    fn need(&mut self, name: &str) -> Result<Node<'a>> {
        self.one(name)?
            .ok_or_else(|| self.error(&format!("missing {name} node")))
    }
    fn finish(self) -> Result<()> {
        if !self.args.is_empty() {
            return Err(self.error("unexpected argument"));
        }
        if let Some(key) = self.props.keys().next() {
            return Err(self.error(&format!("unknown property {key}")));
        }
        if let Some(child) = self.children.first() {
            return Err(self.error(&format!("unknown child {}", child.name().value())));
        }
        Ok(())
    }
}

pub(super) fn document(source: &str) -> Result<Vec<Profile>> {
    let document = KdlDocument::parse_v2(source).map_err(|error| {
        error
            .diagnostics
            .iter()
            .map(|d| {
                format!(
                    "KDL at byte {}: {}{}",
                    d.span.offset(),
                    d,
                    d.help
                        .as_ref()
                        .map(|h| format!(" ({h})"))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    let mut profiles = Vec::new();
    for raw in document.nodes() {
        if raw.name().value() != "device" {
            return Err(format!("expected device at byte {}", raw.span().offset()));
        }
        let mut node = Node::new(raw)?;
        let profile = profile(&mut node)?;
        node.finish()?;
        blueman_rs_profile::binary::encode_profile(&profile)
            .map_err(|e| format!("device {} at byte {}: {e}", profile.id, raw.span().offset()))?;
        profiles.push(profile);
    }
    Ok(profiles)
}

fn profile(n: &mut Node<'_>) -> Result<Profile> {
    let id = n.arg()?;
    let name = n.required("name")?;
    let plugin = n.required("plugin")?;
    let icon = n.default("icon", "audio-headphones-symbolic".into())?;
    let backend = match n.required::<String>("backend")?.as_str() {
        "edifier-v1" => Backend::Edifier(EdifierCodec::V1),
        "edifier-v2" => Backend::Edifier(EdifierCodec::V2),
        "hidpp" => Backend::Hidpp(n.required("product")?),
        "aap" => Backend::Aap,
        _ => return Err(n.error("unknown backend")),
    };
    let mut matching = n.need("match")?;
    let selector: String = matching.arg()?;
    let transport = match backend {
        Backend::Edifier(_) => Match::Gatt {
            service: selector,
            notify: matching.required("notify")?,
            write: matching.required("write")?,
        },
        Backend::Hidpp(_) => Match::Modalias(selector),
        Backend::Aap => {
            let models = if let Some(mut list) = matching.one("models")? {
                let models = list.args()?;
                list.finish()?;
                models
            } else {
                vec![]
            };
            Match::Sdp {
                service: selector,
                models,
            }
        }
    };
    matching.finish()?;
    let controls = n
        .many("control")?
        .into_iter()
        .map(control)
        .collect::<Result<_>>()?;
    let menu = n.one("menu")?.map(menu).transpose()?.unwrap_or_default();
    let prepare = n
        .one("prepare")?
        .map(queries)
        .transpose()?
        .unwrap_or_default();
    let refresh = n
        .one("refresh")?
        .map(queries)
        .transpose()?
        .unwrap_or_default();
    let mut refresh_clear = vec![];
    if let Some(mut c) = n.one("refresh-clear")? {
        refresh_clear = c.args()?;
        c.finish()?;
    }
    let mut refresh_retry = vec![];
    if let Some(mut c) = n.one("refresh-retry")? {
        refresh_retry = c.args()?;
        c.finish()?;
    }
    let mut hid_features = vec![];
    if let Some(mut c) = n.one("hid-features")? {
        hid_features = c.args()?;
        c.finish()?;
    }
    let invalidate_on = n
        .many("invalidate")?
        .into_iter()
        .map(|mut c| {
            let pair = (c.arg()?, c.arg()?);
            c.finish()?;
            Ok(pair)
        })
        .collect::<Result<_>>()?;
    let power_off = n
        .one("power-off")?
        .map(|mut c| -> Result<PowerOff> {
            let power = PowerOff {
                disconnect_grace_ms: c.default("grace-ms", 250)?,
                bytes: c.args()?,
            };
            c.finish()?;
            Ok(power)
        })
        .transpose()?;
    let mut status = vec![];
    if let Some(mut group) = n.one("status")? {
        for raw in std::mem::take(&mut group.children) {
            let mut c = Node::new(raw)?;
            status.push(match raw.name().value() {
                "choice" => StatusItem::Choice(c.arg()?),
                "enabled" => StatusItem::Enabled {
                    key: c.arg()?,
                    label: c.required("label")?,
                },
                _ => return Err(c.error("unknown status item")),
            });
            c.finish()?;
        }
        group.finish()?;
    }
    Ok(Profile {
        id,
        name,
        plugin,
        icon,
        backend,
        matching: transport,
        controls,
        menu,
        prepare,
        refresh,
        refresh_clear,
        refresh_retry,
        hid_features,
        invalidate_on,
        power_off,
        status,
        query_timeout: n.default(
            "query-error",
            match backend {
                Backend::Edifier(_) => "Device did not answer the status query".into(),
                Backend::Hidpp(_) | Backend::Aap => String::new(),
            },
        )?,
        query_timeout_ms: n.default("query-timeout-ms", 3000)?,
    })
}

fn source(n: &mut Node<'_>) -> Result<Source> {
    let fixed = n.optional("fixed")?;
    let cached = n.optional("cached")?;
    match (fixed, cached) {
        (Some(_), Some(_)) => Err(n.error("fixed and cached are mutually exclusive")),
        (Some(value), None) => Ok(Source::Fixed(value)),
        (None, Some(key)) => Ok(Source::Cached {
            key,
            default: n.required("default")?,
        }),
        (None, None) => Ok(Source::Requested),
    }
}

fn expected(mut n: Node<'_>) -> Result<Expected> {
    let check = Expected {
        key: n.arg()?,
        source: source(&mut n)?,
        early_by: n.default("early-by", 0)?,
        min_actual: n.optional("min-actual")?,
        unknown_error: n.optional("unknown-error")?,
    };
    n.finish()?;
    Ok(check)
}

fn options(n: &mut Node<'_>) -> Result<Vec<(i32, String)>> {
    n.many("option")?
        .into_iter()
        .map(|mut c| {
            let option = (c.arg()?, c.arg()?);
            c.finish()?;
            Ok(option)
        })
        .collect()
}

fn control(mut n: Node<'_>) -> Result<Control> {
    let id: String = n.arg()?;
    let label = n.required("label")?;
    let icon = n.default("icon", "audio-headphones-symbolic".into())?;
    let getter = n.required("getter")?;
    let kind = match n.required::<String>("kind")?.as_str() {
        "bool" => Kind::Bool,
        "number" => Kind::Number {
            min: n.required("min")?,
            max: n.required("max")?,
        },
        "choice" => Kind::Choice(options(&mut n)?),
        _ => return Err(n.error("unknown control kind")),
    };
    let expected = n
        .one("expected")?
        .map(expected)
        .transpose()?
        .unwrap_or_else(|| Expected {
            key: id.clone(),
            source: Source::Requested,
            early_by: 0,
            min_actual: None,
            unknown_error: None,
        });
    let readback = n
        .one("readback")?
        .map(|mut c| -> Result<Readback> {
            let defaults = Readback::default();
            let readback = Readback {
                delay_ms: c.default("delay-ms", defaults.delay_ms)?,
                retries: c.default("retries", defaults.retries)?,
                retry_ms: c.default("retry-ms", defaults.retry_ms)?,
                settle_ms: c.default("settle-ms", defaults.settle_ms)?,
                settle_when: c
                    .many("settle")?
                    .into_iter()
                    .map(self::expected)
                    .collect::<Result<_>>()?,
            };
            c.finish()?;
            Ok(readback)
        })
        .transpose()?
        .unwrap_or_default();
    let writes = n
        .many("write")?
        .into_iter()
        .map(|mut c| {
            let when = c.optional("when")?;
            let also = c
                .many("also")?
                .into_iter()
                .map(self::expected)
                .collect::<Result<_>>()?;
            let expected = c.one("expected")?.map(self::expected).transpose()?;
            let mut bytes = vec![];
            for raw in std::mem::take(&mut c.children) {
                let mut part = Node::new(raw)?;
                match raw.name().value() {
                    "bytes" => bytes.extend(part.args::<u8>()?.into_iter().map(Byte::Literal)),
                    "param" => bytes.push(Byte::Value {
                        source: source(&mut part)?,
                        add: part.default("add", 0)?,
                    }),
                    _ => return Err(part.error("expected bytes or param")),
                }
                part.finish()?;
            }
            c.finish()?;
            Ok(Write {
                when,
                bytes,
                also,
                expected,
            })
        })
        .collect::<Result<_>>()?;
    let spec = Control {
        id,
        label,
        icon,
        kind,
        getter,
        writes,
        expected,
        readback,
        unavailable: n.optional("unavailable")?,
        remember_nonzero: n.optional("remember-nonzero")?,
        failure: n.required("failure")?,
    };
    n.finish()?;
    Ok(spec)
}

fn queries(mut n: Node<'_>) -> Result<Vec<Query>> {
    let queries = n
        .many("query")?
        .into_iter()
        .map(|mut c| {
            let command = c.arg()?;
            let missing: Option<String> = c.optional("missing")?;
            let once = c.default("once", false)?;
            if missing.is_some() && once {
                return Err(c.error("missing and once are mutually exclusive"));
            }
            let query = Query {
                command,
                cache: match missing {
                    Some(key) => QueryCache::Missing(key),
                    None if once => QueryCache::Once,
                    None => QueryCache::Always,
                },
                delay_ms: c.default("delay-ms", 0)?,
                after_ms: c.default("after-ms", 0)?,
                optional_timeout: c.default("optional-timeout", false)?,
            };
            c.finish()?;
            Ok(query)
        })
        .collect::<Result<_>>()?;
    n.finish()?;
    Ok(queries)
}

fn format(n: &mut Node<'_>) -> Result<Format> {
    match n.default::<String>("format", "signed".into())?.as_str() {
        "signed" => Ok(Format::Signed),
        "fraction" => Ok(Format::Fraction(n.required("denominator")?)),
        "version" => Ok(Format::Version),
        "frequencies" => Ok(Format::Frequencies),
        "timer" => Ok(Format::Timer),
        _ => Err(n.error("unknown value format")),
    }
}

fn menu(mut n: Node<'_>) -> Result<Vec<MenuItem>> {
    let mut menu = vec![];
    for raw in std::mem::take(&mut n.children) {
        let mut c = Node::new(raw)?;
        menu.push(match raw.name().value() {
            "separator" => MenuItem::Separator,
            "choices" => MenuItem::Choices {
                control: c.arg()?,
                options: options(&mut c)?,
                tooltip: c.optional("tooltip")?,
                unknown_tip: c
                    .one("unknown-tip")?
                    .map(|mut tip| -> Result<(i32, String, String)> {
                        let value = (tip.arg()?, tip.arg()?, tip.arg()?);
                        tip.finish()?;
                        Ok(value)
                    })
                    .transpose()?,
            },
            "toggle" => MenuItem::Toggle {
                control: c.arg()?,
                tooltip: c.optional("tooltip")?,
                unknown_tip: c.optional("unknown-tip")?,
            },
            "stepper" => MenuItem::Stepper {
                control: c.arg()?,
                format: format(&mut c)?,
                unknown: c.default("unknown", "unknown".into())?,
                decrease: c.required("decrease")?,
                increase: c.required("increase")?,
                tooltip: c.optional("tooltip")?,
            },
            "mute" => MenuItem::Mute {
                control: c.arg()?,
                label: c.required("label")?,
                icon: c.required("icon")?,
                muted_tip: c.required("muted-tip")?,
                unmuted_tip: c.required("unmuted-tip")?,
            },
            "info" => MenuItem::Info {
                key: c.arg()?,
                label: c.required("label")?,
                format: format(&mut c)?,
                unknown: c.default("unknown", "unknown".into())?,
                optional: c.default("optional", false)?,
                icon: c.required("icon")?,
                tooltip: c.optional("tooltip")?,
            },
            "action" => {
                let label = c.arg()?;
                let icon = c.required("icon")?;
                let command = match c.required::<String>("command")?.as_str() {
                    "refresh" => Command::Refresh,
                    "power-off" => Command::PowerOff,
                    "set" => Command::Set(c.required("control")?, c.required("value")?),
                    _ => return Err(c.error("unknown action command")),
                };
                MenuItem::Action {
                    label,
                    icon,
                    command,
                    tooltip: c.optional("tooltip")?,
                }
            }
            "details" => MenuItem::Details {
                key: c.arg()?,
                loading: c.required("loading")?,
                unavailable: c.required("unavailable")?,
            },
            _ => return Err(c.error("unknown menu item")),
        });
        c.finish()?;
    }
    n.finish()?;
    Ok(menu)
}
