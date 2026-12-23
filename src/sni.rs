use crate::tray::{Controller, Item, Result, State};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use zbus::{
    blocking::Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Str, Value},
};

pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ICON_PATH: &str = "/org/blueman/sni";
const MENU_PATH: &str = "/org/blueman/sni/menu";
const ICON_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
const SEPARATOR_ID_BIT: i32 = 1 << 30;
type Shared = Arc<Mutex<State>>;
type Properties = HashMap<String, OwnedValue>;
type Layout = (i32, Properties, Vec<OwnedValue>);
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
type Tooltip = (String, Pixmaps, String, String);

fn string(value: &str) -> OwnedValue {
    Str::from(value).into()
}

fn properties(item: &Item, names: &[String]) -> Properties {
    let mut props = if let Some(text) = item.text.as_ref() {
        let label = if item.markup {
            gtk::pango::parse_markup(text, '\0')
                .map(|(_, text, _)| text.to_string())
                .unwrap_or_else(|_| text.clone())
        } else {
            text.clone()
        };
        let mut props = HashMap::from([
            ("label".into(), string(&label)),
            ("enabled".into(), item.sensitive.into()),
        ]);
        if let Some(tooltip) = item.tooltip.as_deref().filter(|text| !text.is_empty()) {
            // DBusMenu clients expose this to assistive technology, not hover popups.
            props.insert(
                "accessible-desc".into(),
                string(&format!("{label}: {tooltip}")),
            );
        }
        if !item.icon.is_empty() {
            props.insert("icon-name".into(), string(&item.icon));
        }
        if !item.children.is_empty() {
            props.insert("children-display".into(), string("submenu"));
        }
        if let Some(kind) = &item.toggle_type {
            props.insert("toggle-type".into(), string(kind));
            props.insert("toggle-state".into(), item.toggle_state.into());
        }
        props
    } else {
        HashMap::from([("type".into(), string("separator"))])
    };
    if !names.is_empty() {
        props.retain(|name, _| names.contains(name));
    }
    props
}

fn property_changes(old: &Item, new: &Item) -> (Properties, Vec<String>) {
    let mut props = Properties::new();
    let mut removed = Vec::new();
    if old.sensitive != new.sensitive {
        props.insert("enabled".into(), new.sensitive.into());
    }
    if old.toggle_state != new.toggle_state && new.toggle_type.is_some() {
        props.insert("toggle-state".into(), new.toggle_state.into());
    }
    if old.tooltip != new.tooltip {
        if let Some(description) =
            properties(new, &["accessible-desc".into()]).remove("accessible-desc")
        {
            props.insert("accessible-desc".into(), description);
        } else {
            removed.push("accessible-desc".into());
        }
    }
    (props, removed)
}

fn child_id(parent: i32, index: usize, item: &Item) -> i32 {
    let id = parent + index as i32 + 1;
    // Clients cache widget types: a separator must never reuse a normal item's ID.
    if item.text.is_none() {
        id | SEPARATOR_ID_BIT
    } else {
        id
    }
}

fn find_item(items: &[Item], id: i32) -> Option<&Item> {
    let separator = id & SEPARATOR_ID_BIT != 0;
    let id = id & !SEPARATOR_ID_BIT;
    for item in items {
        if !separator && id == (item.id + 1) << 8 {
            return Some(item);
        }
        if id >> 8 == item.id + 1 {
            let index = (id & 255) - 1;
            if let Some(child) = usize::try_from(index)
                .ok()
                .and_then(|i| item.children.get(i))
                .filter(|child| child.text.is_none() == separator)
            {
                return Some(child);
            }
        }
    }
    None
}

fn same_layout(old: &[Item], new: &[Item]) -> bool {
    old.len() == new.len()
        && old.iter().zip(new).all(|(old, new)| {
            old.id == new.id
                && old.text == new.text
                && old.icon == new.icon
                && old.markup == new.markup
                && old.toggle_type == new.toggle_type
                && same_layout(&old.children, &new.children)
        })
}

fn changed_layout_parent(old: &[Item], new: &[Item]) -> i32 {
    if old.len() != new.len() {
        return 0;
    }
    let mut changed = None;
    for (old, new) in old.iter().zip(new) {
        if old.id != new.id
            || old.text != new.text
            || old.icon != new.icon
            || old.markup != new.markup
            || old.toggle_type != new.toggle_type
            || old.children.is_empty() != new.children.is_empty()
        {
            return 0;
        }
        if !same_layout(&old.children, &new.children)
            && changed.replace((new.id + 1) << 8).is_some()
        {
            return 0;
        }
    }
    changed.unwrap_or(0)
}

fn layout(items: &[Item], id: i32, depth: i32, names: &[String]) -> zbus::fdo::Result<Layout> {
    let (props, children): (Properties, Vec<(i32, &Item)>) = if id == 0 {
        (
            HashMap::from([("children-display".into(), string("submenu"))]),
            items
                .iter()
                .map(|item| ((item.id + 1) << 8, item))
                .collect(),
        )
    } else {
        let item = find_item(items, id)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("unknown menu id".into()))?;
        (
            properties(item, names),
            item.children
                .iter()
                .enumerate()
                .map(|(index, item)| (child_id(id, index, item), item))
                .collect(),
        )
    };
    let children = if depth == 0 {
        vec![]
    } else {
        children
            .into_iter()
            .map(|(child_id, _)| {
                let child = layout(
                    items,
                    child_id,
                    if depth < 0 { -1 } else { depth - 1 },
                    names,
                )?;
                OwnedValue::try_from(Value::new(child))
                    .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
            })
            .collect::<zbus::fdo::Result<Vec<_>>>()?
    };
    Ok((id, props, children))
}

struct Icon {
    state: Shared,
    controller: Controller,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Icon {
    #[zbus(signal)]
    async fn new_icon(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_status(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        status: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal, name = "NewToolTip")]
    async fn new_tooltip(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
    fn activate(&self, _x: i32, _y: i32) {
        self.controller
            .activate(crate::daemon::model::Action::Manager);
    }
    #[zbus(property)]
    fn category(&self) -> &str {
        "Hardware"
    }
    #[zbus(property)]
    fn id(&self) -> &str {
        "blueman"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "blueman"
    }
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn icon_name(&self) -> String {
        self.state.lock().unwrap().icon.clone()
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        if self.state.lock().unwrap().visible {
            "Active"
        } else {
            "Passive"
        }
    }
    #[zbus(property, name = "ToolTip")]
    fn tooltip(&self) -> Tooltip {
        let state = self.state.lock().unwrap();
        (
            String::new(),
            vec![],
            state.title.clone(),
            state.text.clone(),
        )
    }
    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).unwrap()
    }
}

struct Menu {
    state: Shared,
    controller: Controller,
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(signal)]
    async fn layout_updated(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn items_properties_updated(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        updated: Vec<(i32, Properties)>,
        removed: Vec<(i32, Vec<String>)>,
    ) -> zbus::Result<()>;
    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        let state = self.state.lock().unwrap();
        Ok((
            state.revision,
            layout(&state.menu, parent_id, recursion_depth, &property_names)?,
        ))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, Properties)> {
        let state = self.state.lock().unwrap();
        ids.into_iter()
            .filter_map(|id| {
                if id == 0 {
                    let mut root = HashMap::from([("children-display".into(), string("submenu"))]);
                    if !property_names.is_empty() {
                        root.retain(|name, _| property_names.contains(name));
                    }
                    return Some((id, root));
                }
                find_item(&state.menu, id).map(|item| (id, properties(item, &property_names)))
            })
            .collect()
    }

    fn event(
        &self,
        id: i32,
        event_id: &str,
        _data: Value<'_>,
        _timestamp: u32,
    ) -> zbus::fdo::Result<()> {
        if event_id == "clicked" {
            let state = self.state.lock().unwrap();
            let item = find_item(&state.menu, id)
                .ok_or_else(|| zbus::fdo::Error::InvalidArgs("unknown menu id".into()))?;
            if item.sensitive && item.text.is_some() && item.children.is_empty() {
                self.controller.activate(item.action.clone());
            }
        }
        Ok(())
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }
}

pub struct Sni {
    controller: Controller,
}

impl Sni {
    pub fn new(controller: &Controller, state: Shared) -> Result<Self> {
        let connection = &controller.connection;
        connection.object_server().at(
            ICON_PATH,
            Icon {
                state: state.clone(),
                controller: controller.clone(),
            },
        )?;
        connection.object_server().at(
            MENU_PATH,
            Menu {
                state,
                controller: controller.clone(),
            },
        )?;
        let result = Proxy::new(connection, WATCHER, "/StatusNotifierWatcher", WATCHER)?
            .call::<_, _, ()>("RegisterStatusNotifierItem", &(ICON_PATH,));
        if let Err(error) = result {
            connection.object_server().remove::<Icon, _>(ICON_PATH)?;
            connection.object_server().remove::<Menu, _>(MENU_PATH)?;
            return Err(error.into());
        }
        Ok(Self {
            controller: controller.clone(),
        })
    }

    pub fn update(
        &self,
        state: &State,
        change: &str,
        previous_menu: Option<&[Item]>,
    ) -> Result<()> {
        let connection = &self.controller.connection;
        match change {
            "LayoutUpdated" => {
                let mut layout_parent = 0;
                if let Some(previous) = previous_menu {
                    let mut updated = Vec::new();
                    let mut removed = Vec::new();
                    for item in state.menu.iter() {
                        let Some(old) = previous.iter().find(|old| {
                            old.id == item.id && old.text == item.text && old.icon == item.icon
                        }) else {
                            continue;
                        };
                        let parent_id = (item.id + 1) << 8;
                        let mut add_update = |id, old: &Item, new: &Item| {
                            if old.text != new.text || old.toggle_type != new.toggle_type {
                                return;
                            }
                            let (props, removed_props) = property_changes(old, new);
                            if !props.is_empty() {
                                updated.push((id, props));
                            }
                            if !removed_props.is_empty() {
                                removed.push((id, removed_props));
                            }
                        };
                        add_update(parent_id, old, item);
                        for (index, (old, new)) in
                            old.children.iter().zip(&item.children).enumerate()
                        {
                            add_update(child_id(parent_id, index, new), old, new);
                        }
                    }
                    if !updated.is_empty() || !removed.is_empty() {
                        connection.emit_signal(
                            None::<&str>,
                            MENU_PATH,
                            MENU_INTERFACE,
                            "ItemsPropertiesUpdated",
                            &(updated, removed),
                        )?;
                    }
                    if same_layout(previous, &state.menu) {
                        return Ok(());
                    }
                    layout_parent = changed_layout_parent(previous, &state.menu);
                }
                connection.emit_signal(
                    None::<&str>,
                    MENU_PATH,
                    MENU_INTERFACE,
                    change,
                    &(state.revision, layout_parent),
                )?;
            }
            "NewStatus" => connection.emit_signal(
                None::<&str>,
                ICON_PATH,
                ICON_INTERFACE,
                change,
                &(if state.visible { "Active" } else { "Passive" },),
            )?,
            _ => connection.emit_signal(None::<&str>, ICON_PATH, ICON_INTERFACE, change, &())?,
        }
        Ok(())
    }
}

impl Drop for Sni {
    fn drop(&mut self) {
        let server = self.controller.connection.object_server();
        let _ = server.remove::<Icon, _>(ICON_PATH);
        let _ = server.remove::<Menu, _>(MENU_PATH);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menu_descriptions_are_exported_updated_and_removed() {
        let old = Item {
            text: Some("<b>Send files</b>".into()),
            markup: true,
            tooltip: Some("Enable AirDrop first".into()),
            ..Item::default()
        };
        let props = properties(&old, &[]);
        assert_eq!(
            <&str>::try_from(&props["accessible-desc"]).unwrap(),
            "Send files: Enable AirDrop first"
        );
        assert_eq!(properties(&old, &["accessible-desc".into()]).len(), 1);
        assert!(!properties(&old, &["label".into()]).contains_key("accessible-desc"));
        let mut new = old.clone();
        new.tooltip = Some("Ready to send".into());
        let (changed, removed) = property_changes(&old, &new);
        assert_eq!(
            <&str>::try_from(&changed["accessible-desc"]).unwrap(),
            "Send files: Ready to send"
        );
        assert!(removed.is_empty());
        assert!(same_layout(&[old], &[new.clone()]));
        let previous = new.clone();
        new.tooltip = None;
        let (changed, removed) = property_changes(&previous, &new);
        assert!(changed.is_empty());
        assert_eq!(removed, vec!["accessible-desc"]);
        assert!(!properties(&new, &[]).contains_key("accessible-desc"));
    }

    #[test]
    fn submenu_ids_and_depth() {
        let items = vec![Item {
            id: 256,
            text: Some("Parent".into()),
            icon: "blueman".into(),
            children: vec![Item {
                text: Some("Child".into()),
                icon: "blueman".into(),
                ..Item::default()
            }],
            ..Item::default()
        }];
        assert_eq!(
            find_item(&items, 65793).unwrap().text.as_deref(),
            Some("Child")
        );
        assert!(find_item(&items, 65794).is_none());
        assert!(layout(&items, 0, 0, &[]).unwrap().2.is_empty());
        assert_eq!(layout(&items, 0, -1, &[]).unwrap().2.len(), 1);
        assert!(layout(&items, 99, -1, &[]).is_err());
    }

    #[test]
    fn submenu_separators_never_reuse_normal_item_ids() {
        let mut items = vec![Item {
            id: 256,
            text: Some("iPhone".into()),
            children: vec![Item {
                text: Some("Send files".into()),
                ..Item::default()
            }],
            ..Item::default()
        }];
        let parent = (items[0].id + 1) << 8;
        let normal = child_id(parent, 0, &items[0].children[0]);
        items[0].children[0].text = None;
        let separator = child_id(parent, 0, &items[0].children[0]);
        assert_ne!(normal, separator);
        assert!(find_item(&items, normal).is_none());
        let exported = layout(&items, parent, -1, &[]).unwrap().2;
        let exported: Layout = exported.into_iter().next().unwrap().try_into().unwrap();
        assert_eq!(exported.0, separator);
        let (_, props, children) = layout(&items, separator, -1, &[]).unwrap();
        assert_eq!(<&str>::try_from(&props["type"]).unwrap(), "separator");
        assert!(!props.contains_key("label"));
        assert!(children.is_empty());
        items[0].children[0].text = Some("iPhone notifications enabled".into());
        assert!(find_item(&items, separator).is_none());
        assert!(layout(&items, separator, -1, &[]).is_err());
        assert_eq!(
            find_item(&items, normal).unwrap().text.as_deref(),
            Some("iPhone notifications enabled")
        );
    }

    #[test]
    fn only_structure_requires_layout_update() {
        let old = vec![Item {
            id: 10,
            text: Some("Device".into()),
            children: vec![Item {
                text: Some("Mode".into()),
                toggle_type: Some("radio".into()),
                ..Item::default()
            }],
            ..Item::default()
        }];
        let mut new = old.clone();
        new[0].children[0].sensitive = true;
        new[0].children[0].toggle_state = 1;
        assert!(same_layout(&old, &new));
        new[0].children[0].text = Some("Another mode".into());
        assert!(!same_layout(&old, &new));
        new = old.clone();
        new[0].children.push(Item::default());
        assert!(!same_layout(&old, &new));
    }

    #[test]
    fn submenu_layout_updates_are_scoped() {
        let mut old = vec![Item {
            id: 10,
            text: Some("Headphones".into()),
            children: vec![Item {
                text: Some("Volume: 1".into()),
                ..Item::default()
            }],
            ..Item::default()
        }];
        old.push(Item {
            id: 11,
            text: Some("Recent".into()),
            children: vec![Item::default()],
            ..Item::default()
        });
        let mut new = old.clone();
        new[0].children[0].text = Some("Volume: 2".into());
        assert_eq!(changed_layout_parent(&old, &new), (10 + 1) << 8);
        new[1].children[0].text = Some("Another device".into());
        assert_eq!(changed_layout_parent(&old, &new), 0);
        new = old.clone();
        new.push(Item::default());
        assert_eq!(changed_layout_parent(&old, &new), 0);
    }
}
