use gtk::{gio, glib, prelude::*};
use std::{
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

pub type Properties = HashMap<String, glib::Variant>;
pub type Interfaces = HashMap<String, Properties>;
pub type Objects = BTreeMap<String, Interfaces>;
pub const ADAPTER: &str = "org.bluez.Adapter1";
pub const DEVICE: &str = "org.bluez.Device1";
pub const BATTERY: &str = "org.bluez.Battery1";
pub const ALL_PROFILES: &str = "00000000-0000-0000-0000-000000000000";

pub fn get<T: glib::variant::FromVariant + Default>(props: &Properties, key: &str) -> T {
    props
        .get(key)
        .and_then(|value| value.get())
        .unwrap_or_default()
}

pub fn address(value: &str) -> Option<String> {
    let value = if let Some((_, tail)) = value.rsplit_once("/dev_") {
        tail.replace('_', ":")
    } else {
        value.into()
    };
    let valid = value.len() == 17
        && value.split(':').count() == 6
        && value
            .split(':')
            .all(|pair| pair.len() == 2 && pair.bytes().all(|byte| byte.is_ascii_hexdigit()));
    valid.then(|| value.to_ascii_uppercase())
}

pub fn short_uuid(uuid: &str) -> Option<u16> {
    let uuid = uuid.to_ascii_lowercase();
    if uuid.len() == 36
        && uuid.starts_with("0000")
        && uuid.ends_with("-0000-1000-8000-00805f9b34fb")
    {
        u16::from_str_radix(&uuid[4..8], 16).ok()
    } else {
        None
    }
}

pub fn supports_object_push(props: &Properties) -> bool {
    get::<Vec<String>>(props, "UUIDs")
        .iter()
        .any(|uuid| short_uuid(uuid) == Some(0x1105))
}

pub fn supports_airdrop(props: &Properties) -> bool {
    let data: HashMap<u16, glib::Variant> = get(props, "ManufacturerData");
    let Some(bytes) = data
        .get(&owly_airdrop::proto::ble::APPLE_COMPANY_ID)
        .and_then(|value| value.get::<Vec<u8>>())
    else {
        return false;
    };
    let mut remaining = bytes.as_slice();
    while let [kind, size, rest @ ..] = remaining {
        let Some((payload, next)) = rest.split_at_checked(usize::from(*size)) else {
            break;
        };
        if *kind == 0x05 && payload.len() == 18 && payload[8] == 3 {
            return true;
        }
        remaining = next;
    }
    false
}

pub fn is_iphone(props: &Properties) -> bool {
    get::<bool>(props, "Paired")
        && (get::<String>(props, "Name")
            .to_ascii_lowercase()
            .contains("iphone")
            || (get::<String>(props, "Icon") == "phone"
                && (get::<String>(props, "Modalias")
                    .to_ascii_lowercase()
                    .contains(":v004c")
                    || get::<Vec<String>>(props, "UUIDs").iter().any(|uuid| {
                        matches!(
                            uuid.to_ascii_lowercase().as_str(),
                            "89d3502b-0f36-433a-8ef4-c502ad55f8dc"
                                | "7905f431-b5ce-4e99-a40f-4b1e122d00d0"
                        )
                    }))))
}

pub struct Settings {
    pub inner: Option<gio::Settings>,
}

impl Settings {
    pub fn new(schema: &str) -> Self {
        let inner = gio::SettingsSchemaSource::default()
            .and_then(|source| source.lookup(schema, true))
            .map(|schema| gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None));
        Self { inner }
    }

    pub fn value<T: glib::variant::FromVariant>(&self, key: &str, fallback: T) -> T {
        self.inner
            .as_ref()
            .filter(|s| {
                s.settings_schema()
                    .is_some_and(|schema| schema.has_key(key))
            })
            .and_then(|s| s.value(key).get())
            .unwrap_or(fallback)
    }

    pub fn set(&self, key: &str, value: &glib::Variant) -> Result<(), String> {
        let settings = self
            .inner
            .as_ref()
            .ok_or("settings schema is not installed")?;
        if !settings
            .settings_schema()
            .is_some_and(|schema| schema.has_key(key))
        {
            return Err(format!("setting {key} is not installed"));
        }
        settings
            .set_value(key, value)
            .map_err(|error| error.to_string())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Action {
    #[default]
    None,
    Power,
    Discoverable,
    NetworkSharing(bool),
    AirDrop(bool),
    FindAirDropDevices,
    SendAirDrop(String),
    SendAirDropTo(std::net::SocketAddrV6),
    Disconnect(String),
    AutoConnect(String, bool),
    ProximityLock(String, bool),
    Launch(String),
    SendFiles(String),
    Ams(String, Option<u8>),
    AncsRetry(String),
    Manager,
    Plugins,
    About,
    Quit,
    Connect(String, String),
    Extension(String, super::extensions::Command),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: i32,
    pub text: Option<String>,
    pub icon: String,
    pub sensitive: bool,
    pub markup: bool,
    pub tooltip: Option<String>,
    pub children: Vec<Row>,
    pub action: Action,
    pub toggle_type: Option<&'static str>,
    pub toggle_state: Option<bool>,
}

impl Row {
    pub fn new(id: i32, text: &str, icon: &str, action: Action) -> Self {
        Self {
            id,
            text: Some(text.into()),
            icon: icon.into(),
            sensitive: true,
            markup: false,
            tooltip: None,
            children: vec![],
            action,
            toggle_type: None,
            toggle_state: None,
        }
    }

    pub fn separator(id: i32) -> Self {
        Self {
            text: None,
            ..Self::new(id, "", "", Action::None)
        }
    }

    pub fn wire(&self, top: bool) -> Properties {
        let mut props = Properties::new();
        if top {
            props.insert("id".into(), self.id.to_variant());
        }
        if let Some(text) = &self.text {
            props.extend([
                ("text".into(), text.to_variant()),
                ("icon_name".into(), self.icon.to_variant()),
                ("sensitive".into(), self.sensitive.to_variant()),
                ("markup".into(), self.markup.to_variant()),
            ]);
        }
        if let Some(tooltip) = &self.tooltip {
            props.insert("tooltip".into(), tooltip.to_variant());
        }
        if let Some(kind) = self.toggle_type {
            props.insert("toggle_type".into(), kind.to_variant());
            props.insert(
                "toggle_state".into(),
                self.toggle_state.map(i32::from).unwrap_or(-1).to_variant(),
            );
        }
        if !self.children.is_empty() {
            props.insert(
                "submenu".into(),
                self.children
                    .iter()
                    .map(|item| item.wire(false))
                    .collect::<Vec<_>>()
                    .to_variant(),
            );
        }
        props
    }
}

pub type Menu = Rc<[Rc<Row>]>;

#[derive(Clone, Default, PartialEq)]
pub struct View {
    pub icon: String,
    pub title: String,
    pub text: String,
    pub visible: bool,
    pub powered: bool,
    pub menu: Menu,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn airdrop_support_comes_from_the_advertisement() {
        use owly_airdrop::proto::ble::{Advert, APPLE_COMPANY_ID};

        let mut props = Properties::from([("Name".into(), "Nearby Linux".to_variant())]);
        let advert = Advert::anonymous([1, 2, 3]).manufacturer_data();
        for (company, bytes, expected) in [
            (APPLE_COMPANY_ID, advert.clone(), true),
            (
                APPLE_COMPANY_ID,
                [&[0x01, 1, 0][..], &advert].concat(),
                true,
            ),
            (APPLE_COMPANY_ID, advert[..19].to_vec(), false),
            (0x1234, advert, false),
        ] {
            props.insert(
                "ManufacturerData".into(),
                HashMap::from([(company, bytes.to_variant())]).to_variant(),
            );
            assert_eq!(supports_airdrop(&props), expected);
        }
        let named_phone = Properties::from([
            ("Name".into(), "Test iPhone".to_variant()),
            ("Paired".into(), true.to_variant()),
        ]);
        assert!(!supports_airdrop(&named_phone));
    }

    #[test]
    fn old_autoconnect_addresses_and_service_ids() {
        assert_eq!(
            address("/org/bluez/hci1/dev_B4_E7_B3_20_41_CB").as_deref(),
            Some("B4:E7:B3:20:41:CB")
        );
        assert!(address("AA:BB:CC:DD:EE:FG").is_none());
        assert_eq!(
            short_uuid("00001101-0000-1000-8000-00805f9b34fb"),
            Some(0x1101)
        );
        assert_eq!(short_uuid(ALL_PROFILES), None);
    }
    #[test]
    fn menu_wire_matches_blueman() {
        let row = Row::new(256, "Power", "bluetooth", Action::Power);
        assert_eq!(row.wire(true).to_variant().type_().as_str(), "a{sv}");
        assert_eq!(get::<i32>(&row.wire(true), "id"), 256);
    }
}
